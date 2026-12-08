//! Windows integration: dark title bar, AppUserModelID, Explorer menu, and
//! high-DPI awareness.
//!
//! Everything here is per-user (`HKCU`) unless noted. No administrator rights
//! are needed for the Explorer context menu or the rest of the app.

use std::ffi::c_void;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    IsUserAnAdmin, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify,
    SetCurrentProcessExplicitAppUserModelID, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR};
use winreg::RegKey;
use winreg::RegValue;
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE, REG_NONE};

use comicflow_core::formats;

use crate::file_icons;

/// Stable AppUserModelID used by taskbar grouping and jump lists.
pub const APP_USER_MODEL_ID: &str = "ComicFlow.Rust.Viewer";
const MENU_KEY: &str = "ComicFlow";
const MENU_LABEL: &str = "ComicFlow로 열기";
const CLASSES_ROOT: &str = "Software\\Classes";
const VERSION_VALUE: &str = "Version";
const EXE_VALUE: &str = "ExePath";
const PROGID: &str = "ComicFlow.Image";
const REGISTERED_APP: &str = "ComicFlow";
const CAPABILITIES_PATH: &str = "Software\\ComicFlow\\Capabilities";

/// Return freed pages in the process working set to the OS.
pub fn trim_working_set() {
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Enable per-monitor DPI v2 before any window is created.
pub fn enable_high_dpi() {
    // Winit normally does this as well; calling it early keeps the manifest-free
    // executable crisp at 150/200% scaling even if that changes in the future.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Restrict DLL dependency resolution to System32 and the application
/// directory. Must run before any optional DLL (pdfium, WIC codecs) is loaded,
/// otherwise a DLL planted next to a document or on PATH can be picked up.
pub fn harden_dll_search_order() {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, SetDefaultDllDirectories, SetDllDirectoryW,
    };
    unsafe {
        let _ = SetDllDirectoryW(windows::core::PCWSTR::null());
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
    }
}

/// Set the taskbar/jump-list AppUserModelID.
pub fn set_app_user_model_id() {
    let value: Vec<u16> = APP_USER_MODEL_ID
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR::from_raw(value.as_ptr())) };
}

/// Ask DWM for the immersive dark title bar, or turn it off for light mode.
pub fn set_dark_title_bar(hwnd: isize, dark: bool) -> bool {
    if hwnd == 0 {
        return false;
    }
    let enabled: i32 = i32::from(dark);
    unsafe {
        DwmSetWindowAttribute(
            HWND(hwnd as *mut c_void),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &enabled as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
}

/// True when the current process runs elevated.
pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

// ---------------------------------------------------------------- Explorer menu
fn classes() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

fn directory_menu_key() -> String {
    format!("{CLASSES_ROOT}\\Directory\\shell\\{MENU_KEY}")
}

/// True when the folder verb is present for the current user.
pub fn shell_menu_installed() -> bool {
    classes().open_subkey(directory_menu_key()).is_ok()
}

/// Refresh an existing menu after an update so newly supported extensions
/// (such as `.jxr`) and a moved portable executable are picked up. Returns
/// `None` when the menu is not installed or is already current.
pub fn refresh_shell_menu_if_needed() -> Option<Result<usize, String>> {
    let key = classes().open_subkey(directory_menu_key()).ok()?;
    let version = key.get_value::<String, _>(VERSION_VALUE).ok();
    let exe = key.get_value::<String, _>(EXE_VALUE).ok();
    let expected = strip_verbatim(std::env::current_exe().ok()?)
        .display()
        .to_string();
    let current = version.as_deref() == Some(comicflow_core::VERSION)
        && exe
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(&expected));
    if current {
        return None;
    }
    Some(install_shell_menu())
}

struct ShellTarget {
    path: String,
    placeholder: &'static str,
}

fn shell_targets() -> Vec<ShellTarget> {
    let mut targets = vec![
        ShellTarget {
            path: format!("{CLASSES_ROOT}\\Directory\\shell\\{MENU_KEY}"),
            placeholder: "%1",
        },
        ShellTarget {
            path: format!("{CLASSES_ROOT}\\Directory\\Background\\shell\\{MENU_KEY}"),
            placeholder: "%V",
        },
    ];
    for ext in formats::SUPPORTED_EXTS {
        targets.push(ShellTarget {
            path: format!("{CLASSES_ROOT}\\SystemFileAssociations\\{ext}\\shell\\{MENU_KEY}"),
            placeholder: "%1",
        });
    }
    targets
}

fn legacy_targets() -> Vec<String> {
    formats::SUPPORTED_EXTS
        .iter()
        .map(|ext| format!("{CLASSES_ROOT}\\{ext}\\shell\\{MENU_KEY}"))
        .collect()
}

fn notify_shell() {
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Register (or refresh) the per-user Explorer context menu.
pub fn install_shell_menu() -> Result<usize, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("실행 파일 경로를 찾지 못했습니다: {error}"))?;
    let exe = strip_verbatim(exe);
    let launcher = format!("\"{}\"", exe.display());
    let icon = format!("\"{}\",0", exe.display());
    let exe_text = exe.display().to_string();
    let root = classes();
    let mut written = 0usize;
    let mut failures = Vec::new();

    for target in shell_targets() {
        let result = (|| -> std::io::Result<()> {
            let (key, _) = root.create_subkey(&target.path)?;
            key.set_value("", &MENU_LABEL)?;
            key.set_value("Icon", &icon)?;
            key.set_value("MultiSelectModel", &"Single".to_owned())?;
            key.set_value(VERSION_VALUE, &comicflow_core::VERSION.to_owned())?;
            key.set_value(EXE_VALUE, &exe_text)?;
            let (command, _) = root.create_subkey(format!("{}\\command", target.path))?;
            command.set_value("", &format!("{launcher} -- \"{}\"", target.placeholder))?;
            Ok(())
        })();
        match result {
            Ok(()) => written += 1,
            Err(error) => failures.push(format!("{}: {error}", target.path)),
        }
    }
    for legacy in legacy_targets() {
        let _ = root.delete_subkey_all(legacy);
    }
    notify_shell();

    if failures.is_empty() {
        Ok(written)
    } else {
        Err(format!(
            "{}개 메뉴를 등록하지 못했습니다\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

/// Remove every per-user Explorer menu key written by this build.
pub fn uninstall_shell_menu() -> Result<usize, String> {
    let root = classes();
    let mut removed = 0usize;
    let mut failures = Vec::new();
    let mut paths: Vec<String> = shell_targets()
        .into_iter()
        .map(|target| target.path)
        .collect();
    paths.extend(legacy_targets());

    for path in paths {
        match root.delete_subkey_all(&path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                removed += 1;
            }
            Err(error) => failures.push(format!("{path}: {error}")),
        }
    }
    notify_shell();

    if failures.is_empty() {
        Ok(removed)
    } else {
        Err(format!(
            "{}개 메뉴를 제거하지 못했습니다\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

// ------------------------------------------------------- default applications
/// Extensions offered to Windows Default Apps. Generic `.zip`/`.rar`/`.7z`
/// stay out: taking those over would surprise users who keep a dedicated
/// archive tool. They remain available through the Explorer context menu.
fn association_exts() -> impl Iterator<Item = &'static str> {
    formats::IMAGE_EXTS
        .iter()
        .chain(formats::HDR_EXTS)
        .chain(formats::RAW_EXTS)
        .chain([&".cbz", &".cbr", &".cb7", &".pdf"])
        .copied()
}

/// Per-extension ProgID so each file type can carry its own icon.
fn progid_for(ext: &str) -> String {
    format!(
        "{PROGID}.{}",
        ext.trim_start_matches('.').to_ascii_uppercase()
    )
}

fn register_progid(
    classes: &RegKey,
    progid: &str,
    label: &str,
    icon: &str,
    launcher: &str,
) -> Result<(), String> {
    let (key, _) = classes
        .create_subkey(format!("{CLASSES_ROOT}\\{progid}"))
        .map_err(|error| format!("{progid} ProgID 키를 만들지 못했습니다: {error}"))?;
    key.set_value("", &label.to_owned())
        .map_err(|error| format!("{progid} 이름을 쓰지 못했습니다: {error}"))?;
    key.set_value("FriendlyTypeName", &label.to_owned())
        .map_err(|error| format!("{progid} 형식 이름을 쓰지 못했습니다: {error}"))?;
    let (icon_key, _) = classes
        .create_subkey(format!("{CLASSES_ROOT}\\{progid}\\DefaultIcon"))
        .map_err(|error| format!("{progid} 아이콘 키를 만들지 못했습니다: {error}"))?;
    icon_key
        .set_value("", &icon.to_owned())
        .map_err(|error| format!("{progid} 아이콘을 쓰지 못했습니다: {error}"))?;
    let (command, _) = classes
        .create_subkey(format!("{CLASSES_ROOT}\\{progid}\\shell\\open\\command"))
        .map_err(|error| format!("{progid} 실행 명령 키를 만들지 못했습니다: {error}"))?;
    command
        .set_value("", &launcher.to_owned())
        .map_err(|error| format!("{progid} 실행 명령을 쓰지 못했습니다: {error}"))?;
    Ok(())
}

/// Register ComicFlow as a candidate in Windows Default Apps. Windows 10/11
/// deliberately does not let an application set the actual default itself, so
/// this only publishes the ProgID, Open With entries and Capabilities list.
pub fn register_default_program() -> Result<usize, String> {
    let exe = strip_verbatim(
        std::env::current_exe()
            .map_err(|error| format!("실행 파일 경로를 찾지 못했습니다: {error}"))?,
    );
    let exe_text = exe.display().to_string();
    let launcher = format!("\"{exe_text}\" -- \"%1\"");
    let icon = format!("\"{exe_text}\",0");
    let classes = classes();

    // Keep the generic ProgID as a fallback for registrations written by the
    // first implementation. New file types use per-extension ProgIDs below.
    register_progid(&classes, PROGID, "ComicFlow 이미지", &icon, &launcher)?;

    let mut associations = Vec::new();
    for ext in association_exts() {
        let progid = progid_for(ext);
        let label = format!(
            "ComicFlow {} 파일",
            ext.trim_start_matches('.').to_ascii_uppercase()
        );
        let ext_icon = match file_icons::icon_path(ext) {
            Ok(path) => format!("\"{}\",0", path.display()),
            Err(error) => {
                tracing::warn!(
                    %error,
                    ext,
                    "파일 형식 아이콘을 만들지 못해 기본 아이콘을 사용합니다"
                );
                icon.clone()
            }
        };
        register_progid(&classes, &progid, &label, &ext_icon, &launcher)?;
        let (open_with, _) = classes
            .create_subkey(format!("{CLASSES_ROOT}\\{ext}\\OpenWithProgids"))
            .map_err(|error| format!("{ext} 연결 프로그램 키를 만들지 못했습니다: {error}"))?;
        open_with
            .set_raw_value(
                progid.as_str(),
                &RegValue {
                    bytes: Vec::new().into(),
                    vtype: REG_NONE,
                },
            )
            .map_err(|error| format!("{ext} 연결 프로그램을 쓰지 못했습니다: {error}"))?;
        // Migrate the first implementation's shared Open With entry.
        let _ = open_with.delete_value(PROGID);
        associations.push((ext, progid));
    }
    let count = associations.len();

    let software = RegKey::predef(HKEY_CURRENT_USER);
    let (capabilities, _) = software
        .create_subkey(CAPABILITIES_PATH)
        .map_err(|error| format!("기본 프로그램 정보 키를 만들지 못했습니다: {error}"))?;
    capabilities
        .set_value("ApplicationName", &"ComicFlow".to_owned())
        .map_err(|error| format!("프로그램 이름을 쓰지 못했습니다: {error}"))?;
    capabilities
        .set_value(
            "ApplicationDescription",
            &"만화·웹툰·사진을 위한 Windows 이미지 뷰어".to_owned(),
        )
        .map_err(|error| format!("프로그램 설명을 쓰지 못했습니다: {error}"))?;
    capabilities
        .set_value("ApplicationIcon", &icon)
        .map_err(|error| format!("프로그램 아이콘을 쓰지 못했습니다: {error}"))?;
    capabilities
        .set_value(VERSION_VALUE, &comicflow_core::VERSION.to_owned())
        .map_err(|error| format!("프로그램 버전을 쓰지 못했습니다: {error}"))?;
    capabilities
        .set_value(EXE_VALUE, &exe_text)
        .map_err(|error| format!("프로그램 경로를 쓰지 못했습니다: {error}"))?;
    let (files, _) = capabilities
        .create_subkey("FileAssociations")
        .map_err(|error| format!("파일 연결 목록 키를 만들지 못했습니다: {error}"))?;
    for (ext, progid) in &associations {
        files
            .set_value(*ext, &progid.to_owned())
            .map_err(|error| format!("{ext} 기본 프로그램 항목을 쓰지 못했습니다: {error}"))?;
    }
    let (registered, _) = software
        .create_subkey("Software\\RegisteredApplications")
        .map_err(|error| format!("등록된 프로그램 키를 만들지 못했습니다: {error}"))?;
    registered
        .set_value(REGISTERED_APP, &CAPABILITIES_PATH.to_owned())
        .map_err(|error| format!("등록된 프로그램 항목을 쓰지 못했습니다: {error}"))?;

    notify_shell();
    Ok(count)
}

/// Refresh an existing Default Apps registration after an update or a moved
/// portable executable. Returns `None` when it was never registered or is
/// already current.
pub fn refresh_default_program_if_needed() -> Option<Result<usize, String>> {
    let software = RegKey::predef(HKEY_CURRENT_USER);
    let capabilities = software.open_subkey(CAPABILITIES_PATH).ok()?;
    let version = capabilities.get_value::<String, _>(VERSION_VALUE).ok();
    let exe = capabilities.get_value::<String, _>(EXE_VALUE).ok();
    let expected = strip_verbatim(std::env::current_exe().ok()?)
        .display()
        .to_string();
    let current = version.as_deref() == Some(comicflow_core::VERSION)
        && exe
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(&expected))
        && file_icons::cache_available();
    if current {
        return None;
    }
    Some(register_default_program())
}

/// Remove the Default Apps registration and the Open With entries. Windows
/// keeps any UserChoice the user has already made; it will ask for another app
/// if the ProgID disappears during uninstall.
pub fn unregister_default_program() -> Result<usize, String> {
    let software = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(registered) =
        software.open_subkey_with_flags("Software\\RegisteredApplications", KEY_SET_VALUE)
    {
        let _ = registered.delete_value(REGISTERED_APP);
    }
    let _ = software.delete_subkey_all("Software\\ComicFlow\\Capabilities");
    let _ = software.delete_subkey("Software\\ComicFlow");

    let classes = classes();
    let _ = classes.delete_subkey_all(format!("{CLASSES_ROOT}\\{PROGID}"));

    let mut removed = 0usize;
    let mut failures = Vec::new();
    for ext in association_exts() {
        let progid = progid_for(ext);
        let _ = classes.delete_subkey_all(format!("{CLASSES_ROOT}\\{progid}"));
        let path = format!("{CLASSES_ROOT}\\{ext}\\OpenWithProgids");
        let Ok(open_with) = classes.open_subkey_with_flags(&path, KEY_SET_VALUE) else {
            continue;
        };
        for name in [PROGID, progid.as_str()] {
            match open_with.delete_value(name) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => failures.push(format!("{path}: {error}")),
            }
        }
    }
    file_icons::cleanup();
    notify_shell();

    if failures.is_empty() {
        Ok(removed)
    } else {
        Err(format!(
            "{}개 연결 프로그램 항목을 제거하지 못했습니다\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

/// Open Windows Settings directly on ComicFlow's Default Apps page.
///
/// `LaunchAdvancedAssociationUI` is deprecated and does not open the old
/// association dialog on Windows 10/11; `registeredAppUser` is the supported
/// deep link (Windows 11 2023-04+; older builds open the top Default Apps
/// page and simply ignore the query).
pub fn open_default_apps_ui() -> Result<(), String> {
    let operation = HSTRING::from("open");
    let uri = HSTRING::from("ms-settings:defaultapps?registeredAppUser=ComicFlow");
    let result = unsafe {
        ShellExecuteW(
            None,
            &operation,
            &uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows 설정을 열지 못했습니다 (ShellExecuteW {})",
            result.0 as isize
        ))
    }
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_targets_include_jpeg_xr() {
        let targets = shell_targets();
        for ext in [".jxr", ".wdp", ".hdp"] {
            let suffix = format!(r"\{ext}\shell\{MENU_KEY}");
            assert!(
                targets.iter().any(|target| target.path.ends_with(&suffix)),
                "missing Explorer menu target for {ext}"
            );
        }
    }

    #[test]
    fn default_program_uses_one_progid_per_extension() {
        assert_eq!(progid_for(".jxr"), "ComicFlow.Image.JXR");
        assert_eq!(progid_for(".3fr"), "ComicFlow.Image.3FR");
        assert_eq!(progid_for(".pdf"), "ComicFlow.Image.PDF");
    }

    #[test]
    fn default_program_covers_images_but_not_generic_archives() {
        let exts: Vec<&str> = association_exts().collect();
        for expected in [
            ".jpg", ".png", ".jxr", ".exr", ".nef", ".cbz", ".cbr", ".cb7", ".pdf",
        ] {
            assert!(
                exts.contains(&expected),
                "missing default association: {expected}"
            );
        }
        for excluded in [".zip", ".rar", ".7z"] {
            assert!(
                !exts.contains(&excluded),
                "generic format must stay out of bulk defaults: {excluded}"
            );
        }
    }

    #[test]
    fn strip_verbatim_keeps_unc_roots() {
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\server\share\page.jpg")),
            PathBuf::from(r"\\server\share\page.jpg")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\C:\comics\page.jpg")),
            PathBuf::from(r"C:\comics\page.jpg")
        );
    }
}
