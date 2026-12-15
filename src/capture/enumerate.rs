use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_EXSTYLE, MONITORINFOF_PRIMARY,
    WS_EX_TOOLWINDOW,
};

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub hmonitor: isize,
    pub device_name: String,
    pub friendly_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
}

#[derive(Debug, Clone)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub width: i32,
    pub height: i32,
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let ptr = &mut monitors as *mut Vec<MonitorInfo>;
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(monitor_enum_proc), LPARAM(ptr as isize));
    }

    // Sort primary first, then by device name
    monitors.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.device_name.cmp(&b.device_name))
    });

    for (idx, m) in monitors.iter_mut().enumerate() {
        let primary_tag = if m.is_primary { " (Primary)" } else { "" };
        m.friendly_name = format!(
            "Display {}{} — {}x{}",
            idx + 1,
            primary_tag,
            m.width,
            m.height
        );
    }

    monitors
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmonitor, &mut info.monitorInfo as *mut _).as_bool() {
        let rc = info.monitorInfo.rcMonitor;
        let width = rc.right - rc.left;
        let height = rc.bottom - rc.top;
        let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

        let nul_pos = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let device_name = OsString::from_wide(&info.szDevice[..nul_pos])
            .to_string_lossy()
            .to_string();

        list.push(MonitorInfo {
            hmonitor: hmonitor.0 as isize,
            device_name,
            friendly_name: String::new(),
            x: rc.left,
            y: rc.top,
            width,
            height,
            is_primary,
        });
    }
    TRUE
}

struct WindowEnumCtx {
    list: Vec<WindowInfo>,
    pid_names: HashMap<u32, String>,
}

/// Build a PID -> executable name map using a single ToolHelp snapshot (zero `OpenProcess` calls —
/// faster AND 100% anti-cheat clean since no handle is ever opened to protected game processes).
fn snapshot_process_names() -> HashMap<u32, String> {
    let mut map = HashMap::with_capacity(128);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return map;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                if entry.th32ProcessID != 0 {
                    let nul = entry
                        .szExeFile
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(entry.szExeFile.len());
                    let name = OsString::from_wide(&entry.szExeFile[..nul])
                        .to_string_lossy()
                        .to_string();
                    if !name.is_empty() {
                        map.insert(entry.th32ProcessID, name);
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

pub fn enumerate_windows() -> Vec<WindowInfo> {
    let mut ctx = WindowEnumCtx {
        list: Vec::new(),
        pid_names: snapshot_process_names(),
    };
    unsafe {
        let ptr = &mut ctx as *mut WindowEnumCtx;
        let _ = EnumWindows(Some(window_enum_proc), LPARAM(ptr as isize));
    }
    ctx.list.sort_by(|a, b| {
        a.process_name
            .to_lowercase()
            .cmp(&b.process_name.to_lowercase())
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    ctx.list
}

unsafe extern "system" fn window_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut WindowEnumCtx);

    if !IsWindowVisible(hwnd).as_bool() {
        return TRUE;
    }

    // Skip cloaked UWP / virtual desktop hidden windows
    let mut cloaked: u32 = 0;
    let _ = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut _,
        std::mem::size_of::<u32>() as u32,
    );
    if cloaked != 0 {
        return TRUE;
    }

    // Skip tool windows
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
        return TRUE;
    }

    let text_len = GetWindowTextLengthW(hwnd);
    if text_len <= 0 {
        return TRUE;
    }

    let mut title_buf = vec![0u16; (text_len + 1) as usize];
    let copied = GetWindowTextW(hwnd, &mut title_buf);
    if copied <= 0 {
        return TRUE;
    }
    let title = OsString::from_wide(&title_buf[..copied as usize])
        .to_string_lossy()
        .trim()
        .to_string();
    if title.is_empty() || title == "Program Manager" || title == "Windows Input Experience" {
        return TRUE;
    }

    let mut rect = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rect);
    let width = (rect.right - rect.left).max(0);
    let height = (rect.bottom - rect.top).max(0);
    if !IsIconic(hwnd).as_bool() && (width < 32 || height < 32) {
        return TRUE;
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let process_name = ctx
        .pid_names
        .get(&pid)
        .cloned()
        .unwrap_or_else(|| "Unknown".to_string());

    ctx.list.push(WindowInfo {
        hwnd: hwnd.0 as isize,
        title,
        process_name,
        width,
        height,
    });
    TRUE
}

pub fn find_monitor_by_device(device_name: &str) -> Option<MonitorInfo> {
    let monitors = enumerate_monitors();
    monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(device_name))
        .cloned()
        .or_else(|| monitors.into_iter().next())
}

pub fn find_window_by_match(title: &str, process_name: &str) -> Option<WindowInfo> {
    let list = enumerate_windows();
    // Exact title + process match first
    if let Some(w) = list
        .iter()
        .find(|w| w.title == title && w.process_name.eq_ignore_ascii_case(process_name))
    {
        return Some(w.clone());
    }
    // Exact title match
    if let Some(w) = list.iter().find(|w| w.title == title) {
        return Some(w.clone());
    }
    // Fallback to process name match (e.g., when a game or browser tab title changes)
    if !process_name.is_empty() {
        if let Some(w) = list
            .iter()
            .find(|w| w.process_name.eq_ignore_ascii_case(process_name))
        {
            return Some(w.clone());
        }
    }
    None
}
