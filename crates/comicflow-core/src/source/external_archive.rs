//! RAR/CBR and 7z/CB7 sources.
//!
//! Rather than linking unrar/7z, this uses the tools already present on
//! Windows: bsdtar (`tar.exe`) first, then 7-Zip. Extraction streams to
//! stdout, so no temporary folder is needed.

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use memmap2::Mmap;

use super::{MAX_PAGE_BYTES, MMAP_THRESHOLD, PageBytes, Source, SourceError};
use crate::formats;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// External tools must never block a decode worker forever. The default is
/// generous for a 512 MB page on a slow disk, but finite; an attacker cannot
/// keep the app shut down by making `7z`/`tar` run indefinitely.
fn tool_timeout() -> Duration {
    let seconds = std::env::var("COMICFLOW_TOOL_TIMEOUT_SEC")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (5..=600).contains(value))
        .unwrap_or(120);
    Duration::from_secs(seconds)
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

/// Windows Job Object that owns the extractor's whole process tree.
///
/// Killing a Scoop shim or a 7-Zip helper only terminates the direct child;
/// grandchildren keep the inherited stdout pipe and can continue decompressing
/// a bomb in the background. Assigning the child to a job with
/// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` makes closing this handle terminate
/// every process in the job.
#[cfg(windows)]
struct JobHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl JobHandle {
    fn assign(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows::core::PCWSTR;

        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .is_err()
            {
                let _ = CloseHandle(job);
                return None;
            }
            let process = HANDLE(child.as_raw_handle());
            if AssignProcessToJobObject(job, process).is_err() {
                // The process may already belong to a non-breakaway job
                // (some launchers do this); fall back to plain child.kill().
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }

    fn terminate(&self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
struct JobHandle;

#[cfg(not(windows))]
impl JobHandle {
    fn assign(_child: &Child) -> Option<Self> {
        None
    }

    fn terminate(&self) {}
}

fn kill_tool(child: &mut Child, job: Option<&JobHandle>) {
    if let Some(job) = job {
        job.terminate();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
fn is_elevated() -> bool {
    use windows::Win32::UI::Shell::IsUserAnAdmin;
    unsafe { IsUserAnAdmin().as_bool() }
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}

#[derive(Clone)]
enum Tool {
    Tar,
    SevenZip(PathBuf),
}

pub struct ExternalArchiveSource {
    uid: String,
    display: String,
    path: PathBuf,
    /// `tar` can list some formats it cannot extract (notably RAR on older
    /// Windows bsdtar builds). Remember the switch to 7-Zip instead of retrying
    /// the failing extractor for every page.
    tool: std::sync::RwLock<Tool>,
    fallback_7z: Option<PathBuf>,
    entries: Vec<String>,
}

impl ExternalArchiveSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SourceError> {
        let path = absolute_archive_path(path.as_ref())?;
        if !path.is_file() {
            return Err(SourceError::new(format!(
                "파일이 아닙니다: {}",
                path.display()
            )));
        }

        let fallback_7z = find_7z();
        let (tool, names) = list_entries(&path, fallback_7z.as_deref())?;

        let mut entries: Vec<String> = names
            .into_iter()
            .filter(|name| formats::is_archive_image_name(name))
            .collect();
        if entries.is_empty() {
            return Err(SourceError::new(format!(
                "압축 안에 이미지가 없습니다: {}",
                path.display()
            )));
        }
        entries.sort_by(|a, b| formats::natural_cmp(a, b));

        let display = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());

        Ok(Self {
            uid: format!("archive:{}", path.display()),
            display,
            path,
            tool: std::sync::RwLock::new(tool),
            fallback_7z,
            entries,
        })
    }

    fn using_tar(&self) -> Result<bool, SourceError> {
        self.tool
            .read()
            .map(|tool| matches!(&*tool, Tool::Tar))
            .map_err(|_| SourceError::new("압축 도구 상태가 손상되었습니다"))
    }

    /// Switch permanently to 7-Zip after `tar` listed the archive but could not
    /// extract an entry.
    fn switch_to_seven(&self) {
        let Some(seven) = self.fallback_7z.as_ref() else {
            return;
        };
        if let Ok(mut tool) = self.tool.write() {
            *tool = Tool::SevenZip(seven.clone());
        }
    }

    fn extract_with_seven(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        let program = match self
            .tool
            .read()
            .map_err(|_| SourceError::new("압축 도구 상태가 손상되었습니다"))?
            .clone()
        {
            Tool::SevenZip(program) => program,
            Tool::Tar => self
                .fallback_7z
                .clone()
                .ok_or_else(|| SourceError::new("7-Zip 실행 파일을 찾지 못했습니다"))?,
        };
        extract_7z(&program, &self.path, name)
    }

    fn extract_with_seven_view(&self, name: &str) -> Result<PageBytes, SourceError> {
        let program = match self
            .tool
            .read()
            .map_err(|_| SourceError::new("압축 도구 상태가 손상되었습니다"))?
            .clone()
        {
            Tool::SevenZip(program) => program,
            Tool::Tar => self
                .fallback_7z
                .clone()
                .ok_or_else(|| SourceError::new("7-Zip 실행 파일을 찾지 못했습니다"))?,
        };
        extract_7z_view(&program, &self.path, name)
    }

    fn extract(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        if self.using_tar()? {
            match extract_tar(&self.path, name) {
                Ok(bytes) if !bytes.is_empty() => return Ok(bytes),
                // A size-limit error must not be retried with another
                // extractor: that would decompress the same bomb again.
                Err(error) if error.is_resource_limit() => return Err(error),
                _ => {
                    let result = self.extract_with_seven(name);
                    if result.is_ok() {
                        self.switch_to_seven();
                    }
                    return result;
                }
            }
        }
        self.extract_with_seven(name)
    }

    /// Extract one entry into a delete-on-close temp file and map it. 7z/RAR
    /// entries are decompressed by an external process, so unlike ZIP there is
    /// no in-archive range to map; spooling to disk keeps the decompressed
    /// bytes out of private memory while the decoder reads the mapping.
    fn extract_view(&self, name: &str) -> Result<PageBytes, SourceError> {
        if self.using_tar()? {
            match extract_tar_view(&self.path, name) {
                Ok(view) if !view.is_empty() => return Ok(view),
                Err(error) if error.is_resource_limit() => return Err(error),
                _ => {
                    let result = self.extract_with_seven_view(name);
                    if result.is_ok() {
                        self.switch_to_seven();
                    }
                    return result;
                }
            }
        }
        self.extract_with_seven_view(name)
    }
}

impl Source for ExternalArchiveSource {
    fn uid(&self) -> &str {
        &self.uid
    }

    fn display_name(&self) -> &str {
        &self.display
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.path)
    }

    fn kind(&self) -> &'static str {
        match formats::ext_of(&self.path).as_str() {
            ".rar" | ".cbr" => "rar",
            _ => "7z",
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn page_name(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(String::as_str)
    }

    fn read_page(&self, index: usize) -> Result<Vec<u8>, SourceError> {
        let name = self
            .entries
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        self.extract(name)
    }

    fn read_page_view(&self, index: usize) -> Result<PageBytes, SourceError> {
        let name = self
            .entries
            .get(index)
            .ok_or_else(|| SourceError::new("페이지 범위를 벗어났습니다"))?;
        if std::env::var_os("COMICFLOW_NO_MMAP_SOURCE").is_none() {
            match self.extract_view(name) {
                Ok(view) => return Ok(view),
                // Decompressing the same oversized entry again on the heap
                // would multiply the attack, so stop immediately.
                Err(error) if error.is_resource_limit() => return Err(error),
                // A failed temp-file spool (disk full, permissions) falls
                // through to the heap extraction below.
                Err(_) => {}
            }
        }
        self.extract(name).map(PageBytes::Owned)
    }
}

fn list_entries(path: &Path, seven: Option<&Path>) -> Result<(Tool, Vec<String>), SourceError> {
    let mut errors = Vec::new();

    match list_tar(path) {
        Ok(names) if !names.is_empty() => return Ok((Tool::Tar, names)),
        Ok(_) => errors.push("tar: 빈 목록".to_owned()),
        Err(error) if error.is_resource_limit() => return Err(error),
        Err(error) => errors.push(format!("tar: {error}")),
    }

    if let Some(seven) = seven {
        match list_7z(seven, path) {
            Ok(names) if !names.is_empty() => {
                return Ok((Tool::SevenZip(seven.to_path_buf()), names));
            }
            Ok(_) => errors.push("7z: 빈 목록".to_owned()),
            Err(error) if error.is_resource_limit() => return Err(error),
            Err(error) => errors.push(format!("7z: {error}")),
        }
    } else {
        errors.push("7z: 실행 파일을 찾지 못했습니다".to_owned());
    }

    Err(SourceError::new(format!(
        "압축을 열지 못했습니다 ({}): {}",
        path.display(),
        errors.join(" / ")
    )))
}

/// Hard limits for external tool stdout. A crafted archive can contain
/// millions of entries or one enormous member; neither may be buffered in
/// memory without a bound.
const MAX_LIST_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LIST_ENTRIES: usize = 100_000;
const MAX_MEMBER_NAME: usize = 32 * 1024;

/// Run an external tool and capture at most `limit` bytes of stdout. stderr is
/// inherited so a chatty error message cannot deadlock a pipe, an oversized
/// child is killed instead of growing the buffer, and a watchdog kills tools
/// that ignore EOF on stdin (for example a password prompt on a console).
fn run_capped(mut command: Command, limit: u64) -> Result<Vec<u8>, SourceError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = command
        .spawn()
        .map_err(|error| SourceError::new(error.to_string()))?;
    let job = JobHandle::assign(&child);
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| SourceError::new("외부 도구 출력을 열지 못했습니다"))?;

    // Read stdout on a separate thread while the main thread watches the
    // process. Reading to EOF on the calling thread cannot observe a timeout.
    let (tx, rx) = mpsc::channel();
    let reader = match std::thread::Builder::new()
        .name("comicflow-tool-stdout".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let read = (&mut stdout).take(limit + 1).read_to_end(&mut bytes);
            let _ = tx.send((read, bytes));
        }) {
        Ok(reader) => reader,
        Err(error) => {
            kill_tool(&mut child, job.as_ref());
            return Err(SourceError::new(format!(
                "압축 도구 감시 스레드 실패: {error}"
            )));
        }
    };

    let (status, received) = wait_for_tool_with_rx(&mut child, job.as_ref(), &rx, |(_, bytes)| {
        bytes.len() as u64 > limit
    })?;
    // Closing the job kills any descendant that inherited stdout, so the
    // spool thread reaches EOF instead of waiting for TOOL_DRAIN_TIMEOUT.
    drop(job);
    let Some(status) = status else {
        return Err(SourceError::resource_limit("압축 도구 출력이 너무 큽니다"));
    };
    let (read, bytes) = match received {
        Some(result) => result,
        None => recv_tool_result(&rx)?,
    };
    let _ = reader.join();

    if bytes.len() as u64 > limit {
        return Err(SourceError::resource_limit("압축 도구 출력이 너무 큽니다"));
    }
    if let Err(error) = read {
        return Err(error.into());
    }
    if !status.success() {
        return Err(SourceError::new("외부 압축 도구가 실패했습니다"));
    }
    Ok(bytes)
}

/// Wait for `child`, killing it when `tool_timeout()` expires or when the
/// producer reports that it crossed the output cap. The reader/spool thread
/// owns stdout, so killing the child also unblocks that thread.
/// A timeout is not a transient decode failure: retrying the same tool or a
/// different extractor can multiply the wait and decompress a bomb again.
fn wait_for_tool_with_rx<T>(
    child: &mut Child,
    job: Option<&JobHandle>,
    rx: &mpsc::Receiver<T>,
    is_over_limit: impl Fn(&T) -> bool,
) -> Result<(Option<std::process::ExitStatus>, Option<T>), SourceError> {
    let started = Instant::now();
    let timeout = tool_timeout();
    let mut received: Option<T> = None;
    loop {
        if received.is_none()
            && let Ok(value) = rx.try_recv()
        {
            // A solid 7z/RAR can keep decompressing after its stdout pipe is
            // closed. Stopping the process as soon as the spool/reader reports
            // the limit avoids waiting for the full tool timeout.
            if is_over_limit(&value) {
                kill_tool(child, job);
                return Ok((None, Some(value)));
            }
            received = Some(value);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok((Some(status), received)),
            Ok(None) => {}
            Err(error) => {
                kill_tool(child, job);
                return Err(error.into());
            }
        }
        if started.elapsed() > timeout {
            kill_tool(child, job);
            return Err(SourceError::resource_limit(
                "압축 도구 실행 시간이 너무 깁니다",
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A descendant can inherit stdout and keep the pipe open after the direct
/// child exits. Do not let that block a decode worker forever.
const TOOL_DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

fn recv_tool_result<T>(rx: &mpsc::Receiver<T>) -> Result<T, SourceError> {
    rx.recv_timeout(TOOL_DRAIN_TIMEOUT)
        .map_err(|_| SourceError::resource_limit("압축 도구 출력을 기다리는 시간이 너무 깁니다"))
}

/// bsdtar normally emits UTF-8, but archives created by older Korean
/// Windows tools can carry CP949 member names. Prefer UTF-8 and fall back to
/// the Windows Korean code page (EUC-KR in `encoding_rs` is windows-949)
/// instead of replacing every non-ASCII byte with U+FFFD.
fn decode_tool_text(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => encoding_rs::EUC_KR.decode_without_bom_handling(bytes).0,
    }
}

fn list_tar(path: &Path) -> Result<Vec<String>, SourceError> {
    let mut command = tar_command();
    command.arg("-tf").arg(path);
    let stdout = run_capped(command, MAX_LIST_BYTES)?;
    let names: Vec<String> = decode_tool_text(&stdout)
        .lines()
        .map(|line| line.trim_end_matches('\r').to_owned())
        .filter(|line| !line.is_empty() && line.len() <= MAX_MEMBER_NAME)
        // Stop allocating at the cap + 1; the old check ran only after the
        // whole (16 MB bounded but still millions of lines) listing was built.
        .take(MAX_LIST_ENTRIES + 1)
        .collect();
    if names.len() > MAX_LIST_ENTRIES {
        return Err(SourceError::resource_limit("압축 항목이 너무 많습니다"));
    }
    Ok(names)
}

fn list_7z(program: &Path, path: &Path) -> Result<Vec<String>, SourceError> {
    let mut command = Command::new(program);
    hide_console(&mut command);
    command
        .args(["l", "-slt", "-ba", "-sccUTF-8", "-p-", "-y", "-bd"])
        .arg(path);
    let stdout = run_capped(command, MAX_LIST_BYTES)?;

    let text = decode_tool_text(&stdout);
    let mut names = Vec::new();
    let mut current_path: Option<String> = None;
    let mut is_folder = false;
    let mut overflow = false;

    // `-slt` separates records with a blank line. Do not trim the value:
    // leading/trailing spaces belong to the real member name. The archive
    // summary block (Path = <archive>, Type = 7z, ...) has no Folder marker,
    // so filter it out by requiring an image extension later.
    let flush = |names: &mut Vec<String>,
                 current_path: &mut Option<String>,
                 is_folder: &mut bool,
                 overflow: &mut bool| {
        if let Some(value) = current_path.take()
            && !*is_folder
            && seven_member_is_usable(&value)
        {
            if names.len() >= MAX_LIST_ENTRIES {
                *overflow = true;
            } else {
                names.push(value);
            }
        }
        *is_folder = false;
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush(&mut names, &mut current_path, &mut is_folder, &mut overflow);
            continue;
        }
        if let Some(value) = line.strip_prefix("Path = ") {
            flush(&mut names, &mut current_path, &mut is_folder, &mut overflow);
            current_path = Some(value.to_owned());
        } else if line == "Folder = +" {
            is_folder = true;
        }
    }
    flush(&mut names, &mut current_path, &mut is_folder, &mut overflow);

    if overflow || names.len() > MAX_LIST_ENTRIES {
        return Err(SourceError::resource_limit("압축 항목이 너무 많습니다"));
    }
    Ok(names)
}

fn extract_tar(path: &Path, name: &str) -> Result<Vec<u8>, SourceError> {
    run_capped(tar_extract_command(path, name), MAX_PAGE_BYTES)
}

fn extract_7z(program: &Path, path: &Path, name: &str) -> Result<Vec<u8>, SourceError> {
    // `list_tar` can supply the name when tar lists the archive but the
    // extraction falls back to 7-Zip; validate at the 7-Zip boundary as well.
    if !seven_member_is_usable(name) {
        return Err(SourceError::new("허용되지 않는 압축 항목 이름입니다"));
    }
    run_capped(seven_extract_command(program, path, name), MAX_PAGE_BYTES)
}

/// bsdtar treats member names as patterns, so `[group] 01.jpg` would not match
/// itself. Escape the pattern metacharacters so the name matches exactly.
fn tar_member_pattern(name: &str) -> String {
    let mut pattern = String::with_capacity(name.len() + 4);
    for ch in name.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[' | ']') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

/// 7-Zip has no escaping for wildcards and treats a leading `@` as a list file,
/// so such names are not offered as pages at all.
fn seven_member_is_usable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MEMBER_NAME
        && !name.starts_with('@')
        && !name.contains(['*', '?', '\0'])
}

fn tar_extract_command(path: &Path, name: &str) -> Command {
    let mut command = tar_command();
    command
        .arg("-xOf")
        .arg(path)
        .arg("--")
        .arg(tar_member_pattern(name));
    command
}

fn seven_extract_command(program: &Path, path: &Path, name: &str) -> Command {
    let mut command = Command::new(program);
    hide_console(&mut command);
    command
        // `-p-` supplies a dummy password instead of letting an encrypted
        // archive prompt on the console. `-y` and `-bd` make every other
        // prompt/progress interaction non-interactive as well.
        .args(["x", "-so", "-sccUTF-8", "-p-", "-y", "-bd"])
        .arg(path)
        .arg("--")
        .arg(name);
    command
}

fn extract_tar_view(path: &Path, name: &str) -> Result<PageBytes, SourceError> {
    extract_to_view(tar_extract_command(path, name))
}

fn extract_7z_view(program: &Path, path: &Path, name: &str) -> Result<PageBytes, SourceError> {
    if !seven_member_is_usable(name) {
        return Err(SourceError::new("허용되지 않는 압축 항목 이름입니다"));
    }
    extract_to_view(seven_extract_command(program, path, name))
}

/// Spool an external extractor's stdout to a delete-on-close file, then map it
/// (large entries) or read it back (small entries). The child's stderr is
/// suppressed; if extraction fails the caller retries via the heap path, which
/// reports the tool's message.
fn extract_to_view(mut command: Command) -> Result<PageBytes, SourceError> {
    let (file, path) = create_temp_file()?;
    // Every early return below must remove the spool file on platforms without
    // FILE_FLAG_DELETE_ON_CLOSE. A guard also covers a panic between creation
    // and the normal cleanup path.
    let _temp_guard = TempPathGuard(path.clone());
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| SourceError::new(error.to_string()))?;
    let job = JobHandle::assign(&child);
    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            kill_tool(&mut child, job.as_ref());
            return Err(SourceError::new("압축 추출 출력을 열지 못했습니다"));
        }
    };

    // Copy on a separate thread so the watchdog can enforce a timeout while
    // the archive tool is still writing. Past the cap, dropping stdout closes
    // the pipe and makes the child stop.
    let (tx, rx) = mpsc::channel();
    let writer = match std::thread::Builder::new()
        .name("comicflow-tool-spool".to_owned())
        .spawn(move || {
            let mut file = file;
            let copy_result = io::copy(&mut (&mut stdout).take(MAX_PAGE_BYTES + 1), &mut file);
            let _ = tx.send((copy_result, file));
        }) {
        Ok(writer) => writer,
        Err(error) => {
            kill_tool(&mut child, job.as_ref());
            return Err(SourceError::new(format!("압축 추출 스레드 실패: {error}")));
        }
    };

    let (status, received) = wait_for_tool_with_rx(
        &mut child,
        job.as_ref(),
        &rx,
        |(written, _)| matches!(written, Ok(written) if *written > MAX_PAGE_BYTES),
    )?;
    // Kill any descendant that still holds the stdout pipe before joining the
    // spool thread.
    drop(job);
    let Some(status) = status else {
        return Err(SourceError::resource_limit("압축 항목이 너무 큽니다"));
    };
    let (copy_result, mut file) = match received {
        Some(result) => result,
        None => recv_tool_result(&rx)?,
    };
    let _ = writer.join();

    match copy_result {
        Ok(written) if written <= MAX_PAGE_BYTES => {}
        Ok(_) => {
            drop(file);
            remove_temp(&path);
            return Err(SourceError::resource_limit("압축 항목이 너무 큽니다"));
        }
        Err(error) => {
            drop(file);
            remove_temp(&path);
            return Err(error.into());
        }
    }
    if !status.success() {
        drop(file);
        remove_temp(&path);
        return Err(SourceError::new("압축 추출 실패"));
    }

    let length = file.metadata()?.len();
    // `%TEMP%` can be redirected to a network share or reached through a
    // junction; mapping there has the same STATUS_IN_PAGE_ERROR risk as a page
    // mapped directly from an SMB folder. Resolve the parent directory: the
    // temp file itself is held with share_mode(0), so canonicalizing it would
    // fail with a sharing violation.
    let map_ok = path
        .parent()
        .and_then(|parent| std::fs::canonicalize(parent).ok())
        .map(|resolved| super::is_local_fixed_drive(&resolved))
        .unwrap_or(false);
    if length < MMAP_THRESHOLD || !map_ok {
        file.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::with_capacity(length as usize);
        file.read_to_end(&mut bytes)?;
        drop(file);
        remove_temp(&path);
        return Ok(PageBytes::Owned(bytes));
    }

    // SAFETY: read-only mapping; the caller decodes before dropping the view.
    let map = unsafe { Mmap::map(&file)? };
    // Keep the handle: on Windows FILE_FLAG_DELETE_ON_CLOSE removes the spool
    // file only when the view (and therefore the handle) is dropped.
    Ok(PageBytes::Mapped { map, _file: file })
}

fn create_temp_file() -> io::Result<(File, PathBuf)> {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};

    // RandomState is seeded by the OS, so the name is not predictable from
    // the PID/sequence and cannot be pre-created to disable extraction.
    for _ in 0..8 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed));
        let token = hasher.finish();
        let path = std::env::temp_dir().join(format!(
            "comicflow-archive-{}-{token:016x}.bin",
            std::process::id(),
        ));
        #[cfg(windows)]
        let opened = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                // The extracted bytes are memory-mapped below. Deny every
                // other handle, including readers, so another process cannot
                // watch the decoded page or pre-empt the name.
                .share_mode(0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                .open(&path)
        };
        #[cfg(not(windows))]
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path);

        match opened {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "임시 파일을 생성하지 못했습니다",
    ))
}

#[cfg(not(windows))]
fn remove_temp(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(windows)]
fn remove_temp(_path: &Path) {
    // FILE_FLAG_DELETE_ON_CLOSE removes the file with the last handle.
}

struct TempPathGuard(PathBuf);

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        remove_temp(&self.0);
    }
}

/// Resolve the shell's System32 directory (`FOLDERID_System`). An elevated
/// process must not trust `%SystemRoot%`, which is inherited from the
/// unelevated parent and can point at an attacker-writable directory.
#[cfg(windows)]
fn known_system32() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_System, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let ptr = unsafe { SHGetKnownFolderPath(&FOLDERID_System, KF_FLAG_DEFAULT, None) }.ok()?;
    let path = unsafe { ptr.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(ptr.0 as *const core::ffi::c_void)) };
    path
}

/// Always the system `tar.exe`. A bare `tar` name would be resolved from the
/// current directory first on Windows, which is the folder being browsed.
/// `%SystemRoot%` is used so Windows installations on another drive work, but
/// an elevated process resolves System32 through the shell instead.
fn tar_command() -> Command {
    #[cfg(windows)]
    let tar_path = if is_elevated() {
        known_system32()
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"))
            .join("tar.exe")
    } else {
        std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("System32")
            .join("tar.exe")
    };
    #[cfg(not(windows))]
    let tar_path = PathBuf::from("tar");

    let mut command = Command::new(tar_path);
    hide_console(&mut command);
    command
}

/// Look a program up on `PATH` using absolute directories only, so a copy in
/// the current directory is never picked up.
fn find_on_path(file: &str) -> Option<PathBuf> {
    find_in_path_value(std::env::var_os("PATH")?.as_os_str(), file)
}

fn find_in_path_value(path: &std::ffi::OsStr, file: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(file))
        .find(|candidate| candidate.is_file())
}

/// Program Files locations from the shell, not from inherited environment
/// variables. An elevated process must not trust `%ProgramFiles%` supplied by
/// the unelevated parent.
#[cfg(windows)]
fn known_program_files() -> Vec<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    };

    let mut dirs = Vec::new();
    for folder in [&FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86] {
        let Ok(ptr) = (unsafe { SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None) }) else {
            continue;
        };
        if let Ok(path) = unsafe { ptr.to_string() } {
            dirs.push(PathBuf::from(path));
        }
        unsafe { CoTaskMemFree(Some(ptr.0 as *const core::ffi::c_void)) };
    }
    dirs
}

#[cfg(not(windows))]
fn known_program_files() -> Vec<PathBuf> {
    Vec::new()
}

fn find_7z() -> Option<PathBuf> {
    // An elevated process must not execute an EXE from a directory an
    // ordinary user can modify (scoop shims, LocalAppData, PATH). Resolve the
    // system Program Files directories through the shell as well, because the
    // environment variables are inherited from the parent process.
    if is_elevated() {
        return known_program_files()
            .into_iter()
            .map(|dir| dir.join("7-Zip").join("7z.exe"))
            .find(|path| path.is_file());
    }

    let mut candidates = Vec::new();
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(program_files).join("7-Zip").join("7z.exe"));
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(program_files).join("7-Zip").join("7z.exe"));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        // Prefer the real executable over the Scoop shim. Killing a shim only
        // terminates the wrapper while the real 7z.exe keeps the inherited
        // stdout pipe open and continues decompressing in the background.
        candidates.push(
            PathBuf::from(&profile)
                .join("scoop")
                .join("apps")
                .join("7zip")
                .join("current")
                .join("7z.exe"),
        );
        candidates.push(
            PathBuf::from(profile)
                .join("scoop")
                .join("shims")
                .join("7z.exe"),
        );
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Programs")
                .join("7-Zip")
                .join("7z.exe"),
        );
    }

    candidates
        .into_iter()
        .find(|path| path.is_file())
        .or_else(|| find_on_path("7z.exe"))
}

/// Turn a user-supplied archive path into an absolute path. External tools
/// otherwise interpret a relative name beginning with `-` or `@` as a CLI
/// option/list file. Windows verbatim prefixes are stripped because 7-Zip and
/// bsdtar do not consistently accept `\\?\` paths.
fn absolute_archive_path(path: &Path) -> Result<PathBuf, SourceError> {
    let absolute = std::path::absolute(path).map_err(|error| {
        SourceError::new(format!(
            "압축 경로를 절대 경로로 바꾸지 못했습니다: {error}"
        ))
    })?;
    #[cfg(windows)]
    {
        let text = absolute.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(absolute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_cp949_tool_output() {
        // CP949 bytes for "한글".
        assert_eq!(decode_tool_text(&[0xC7, 0xD1, 0xB1, 0xDB]), "한글");
        assert_eq!(decode_tool_text(b"plain"), "plain");
    }

    #[test]
    fn archive_paths_are_absolute() {
        for name in ["-evil.cb7", "@list.cb7"] {
            let path = absolute_archive_path(Path::new(name)).expect("absolute path");
            assert!(path.is_absolute(), "{path:?}");
            let text = path.to_string_lossy();
            assert!(!text.starts_with('-') && !text.starts_with('@'), "{path:?}");
        }
    }

    #[test]
    fn tar_pattern_escapes_metacharacters() {
        assert_eq!(tar_member_pattern("[G] 01.jpg"), r"\[G\] 01.jpg");
        assert_eq!(tar_member_pattern("a*b?c"), r"a\*b\?c");
        assert_eq!(tar_member_pattern(r"x\y"), r"x\\y");
        assert_eq!(tar_member_pattern("plain 01.jpg"), "plain 01.jpg");
    }

    #[test]
    fn seven_zip_extraction_rejects_wildcard_and_list_file_names() {
        // Validation must happen before a process is spawned.
        let bogus = Path::new("definitely-missing-executable");
        assert!(extract_7z(bogus, Path::new("missing.7z"), "@list.txt").is_err());
        assert!(extract_7z(bogus, Path::new("missing.7z"), "a*.jpg").is_err());
        assert!(extract_7z_view(bogus, Path::new("missing.7z"), "x?.jpg").is_err());
    }

    #[test]
    fn seven_zip_skips_wildcard_and_list_file_names() {
        assert!(seven_member_is_usable("[G] 01.jpg"));
        assert!(seven_member_is_usable("-dash.jpg"));
        assert!(!seven_member_is_usable("a*.jpg"));
        assert!(!seven_member_is_usable("x?.jpg"));
        assert!(!seven_member_is_usable("@list.txt"));
        assert!(!seven_member_is_usable(""));
    }

    #[test]
    fn tar_command_uses_system_root() {
        let command = tar_command();
        let program = command.get_program().to_string_lossy().to_lowercase();
        assert!(program.contains("system32"), "{program}");
        assert!(program.ends_with("tar.exe"), "{program}");
    }

    #[test]
    fn seven_zip_rejects_very_long_names() {
        let long = "a".repeat(MAX_MEMBER_NAME + 1);
        assert!(!seven_member_is_usable(&long));
    }

    #[test]
    fn path_lookup_ignores_relative_directories() {
        let dir = std::env::temp_dir().join(format!("cf-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("comicflow-probe.exe"), b"x").unwrap();
        let path = std::env::join_paths([PathBuf::from("relative-dir"), dir.clone()]).unwrap();
        assert_eq!(
            find_in_path_value(&path, "comicflow-probe.exe"),
            Some(dir.join("comicflow-probe.exe"))
        );
        assert_eq!(find_in_path_value(&path, "missing-probe.exe"), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn maps_large_external_entries() {
        let Some(seven) = find_7z() else {
            return; // 7-Zip is optional on developer machines.
        };
        let dir = std::env::temp_dir().join(format!(
            "comicflow-7z-view-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let data = vec![0x41u8; (MMAP_THRESHOLD + 2048) as usize];
        std::fs::write(dir.join("page01.bmp"), &data).unwrap();
        let archive = dir.join("test.cb7");
        let status = Command::new(&seven)
            .current_dir(&dir)
            .args(["a", "-t7z"])
            .arg(&archive)
            .arg("page01.bmp")
            .output()
            .unwrap();
        assert!(status.status.success());

        let source = ExternalArchiveSource::open(&archive).unwrap();
        let view = source.read_page_view(0).unwrap();
        assert!(
            view.is_mapped(),
            "large 7z entry should be spooled + mapped"
        );
        assert_eq!(view.len(), data.len());
        assert_eq!(&view.as_slice()[..8], &data[..8]);
        drop(view);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
