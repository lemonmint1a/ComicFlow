//! Monitor placement for automated visual tests.
//!
//! `--monitor 2` puts the window on the first non-primary monitor. This keeps
//! scripted screenshot runs out of the way while still exercising the real
//! window/GPU path.

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::core::BOOL;

#[derive(Debug, Clone, Copy)]
struct Monitor {
    x: i32,
    y: i32,
    primary: bool,
    dpi: u32,
}

/// Top-left position for the requested 1-based monitor index.
///
/// Monitor 1 is the primary display; 2..n are the remaining monitors ordered
/// left-to-right.
pub fn position_for_monitor(index: usize) -> Option<(f32, f32)> {
    if index == 0 {
        return None;
    }
    let monitor = monitor_at(index)?;

    // Keep a small margin so the title bar is clearly on the target screen.
    // `with_position` takes logical points, while monitor coordinates are
    // physical pixels; dividing keeps the window on the target at 150/200%.
    Some((
        (monitor.x as f32 + 48.0) / monitor.scale(),
        (monitor.y as f32 + 48.0) / monitor.scale(),
    ))
}

/// Effective DPI scale (1.0 = 96 DPI) of the requested 1-based monitor.
pub fn scale_for_monitor(index: usize) -> Option<f32> {
    monitor_at(index).map(Monitor::scale)
}

pub fn monitor_count() -> usize {
    ordered_monitors().len()
}

impl Monitor {
    fn scale(self) -> f32 {
        (self.dpi.max(96) as f32) / 96.0
    }
}

fn monitor_at(index: usize) -> Option<Monitor> {
    if index == 0 {
        return None;
    }
    let monitors = ordered_monitors();
    monitors
        .get(index - 1)
        .or_else(|| monitors.first())
        .copied()
}

fn ordered_monitors() -> Vec<Monitor> {
    let mut monitors: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor),
            LPARAM(&mut monitors as *mut Vec<Monitor> as isize),
        );
    }
    monitors.sort_by_key(|monitor| {
        if monitor.primary {
            (0, 0)
        } else {
            (1, monitor.x)
        }
    });
    monitors
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _dc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let monitors = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let work = info.rcWork;
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        monitors.push(Monitor {
            x: work.left,
            y: work.top,
            primary: info.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            dpi: dpi_x,
        });
    }
    BOOL(1)
}
