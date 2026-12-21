//! Windows bits for the tray app.

use std::ffi::c_void;
use std::path::PathBuf;

use pms_common::win::{self, wide, Hive};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{GetLastError, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, GetWindowLongPtrW, SetForegroundWindow, SetWindowLongPtrW,
};

pub const AUMID: &str = "Flash.PlexMediaServerService";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "PlexServiceTray";

/// Only one tray app per signed-in user. Keeps the mutex for the life of the process.
pub fn single_instance() -> bool {
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name = wide(r"Local\PlexMediaServerServiceTray");
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return true;
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        // Deliberately never closed.
        std::mem::forget(win::OwnedHandle(h));
        !exists
    }
}

pub fn find_window(title: &str) -> HWND {
    let t = wide(title);
    unsafe { FindWindowW(std::ptr::null(), t.as_ptr()) }
}

pub fn foreground_window() -> HWND {
    unsafe { GetForegroundWindow() }
}

pub fn bring_to_front(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe { SetForegroundWindow(hwnd) };
    }
}

/// Keep a window out of the taskbar and Alt+Tab (for the flyout).
pub fn make_tool_window(hwnd: HWND) {
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (style | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW);
    }
}

/// Dark or light title bar to match the theme (Windows 10 20H1 and later).
pub fn set_dark_title_bar(hwnd: HWND, dark: bool) {
    const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
    if hwnd.is_null() {
        return;
    }
    let value: i32 = if dark { 1 } else { 0 };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as _,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Move a frameless window with the mouse, exactly as if its title bar were dragged
/// (so snapping to screen edges works too).
pub fn start_window_drag(hwnd: HWND) {
    send_nc_mouse_down(hwnd, 2); // HTCAPTION
}

/// Resize from the bottom-right corner.
pub fn start_window_resize(hwnd: HWND) {
    send_nc_mouse_down(hwnd, 17); // HTBOTTOMRIGHT
}

fn send_nc_mouse_down(hwnd: HWND, hit: usize) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
    const WM_NCLBUTTONDOWN: u32 = 0x00A1;
    if hwnd.is_null() {
        return;
    }
    unsafe {
        ReleaseCapture();
        SendMessageW(hwnd, WM_NCLBUTTONDOWN, hit, 0);
    }
}

const SHOW_EVENT: &str = r"Local\PlexMediaServerServiceTrayShow";

/// The first copy listens on this; starting the tray app again sets it to open the flyout.
pub fn create_show_event() -> Option<win::OwnedHandle> {
    use windows_sys::Win32::System::Threading::CreateEventW;
    let name = wide(SHOW_EVENT);
    // Auto-reset: cleared as soon as it's seen.
    let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
    (!h.is_null()).then(|| win::OwnedHandle(h))
}

/// Called by a second copy before it exits.
pub fn signal_show_event() {
    use windows_sys::Win32::System::Threading::{OpenEventW, SetEvent};
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    let name = wide(SHOW_EVENT);
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !h.is_null() {
            SetEvent(h);
            drop(win::OwnedHandle(h));
        }
    }
}

/// Make the right-click menu follow the theme. Windows only themes classic menus dark when the
/// app asks, through two unnamed functions in uxtheme.dll (the same ones Explorer and Terminal use).
/// mode: 0 auto (follow Windows), 1 light, 2 dark.
pub fn set_menu_theme(mode: i32) {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemes = unsafe extern "system" fn();
    // PreferredAppMode: 1 = follow Windows, 2 = always dark, 3 = always light.
    let app_mode = match mode {
        1 => 3,
        2 => 2,
        _ => 1,
    };
    unsafe {
        let lib = LoadLibraryW(wide("uxtheme.dll").as_ptr());
        if lib.is_null() {
            return;
        }
        // Ordinal 135 = SetPreferredAppMode, 136 = FlushMenuThemes (Windows 10 1903 and later).
        if let Some(f) = GetProcAddress(lib, 135usize as *const u8) {
            let set: SetPreferredAppMode = std::mem::transmute(f);
            set(app_mode);
        }
        if let Some(f) = GetProcAddress(lib, 136usize as *const u8) {
            let flush: FlushMenuThemes = std::mem::transmute(f);
            flush();
        }
    }
}

/// The usable desktop area (without the taskbar) of the monitor at a point.
pub fn work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    const MONITOR_DEFAULTTONEAREST: u32 = 2;
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut info) != 0 {
            let r: RECT = info.rcWork;
            return (r.left, r.top, r.right, r.bottom);
        }
    }
    (0, 0, 1920, 1080)
}

/// Windows "app mode" is dark.
pub fn system_dark() -> bool {
    win::reg_get_dword(
        Hive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    ) == Some(0)
}

pub fn start_at_signin() -> bool {
    win::reg_get_string(Hive::CurrentUser, RUN_KEY, RUN_VALUE).is_some()
}

pub fn set_start_at_signin(on: bool) {
    if on {
        if let Ok(exe) = std::env::current_exe() {
            win::reg_set_string(Hive::CurrentUser, RUN_KEY, RUN_VALUE, &format!("\"{}\"", exe.display()));
        }
    } else {
        win::reg_delete_value(Hive::CurrentUser, RUN_KEY, RUN_VALUE);
    }
}

/// Where the settings window was, to open it there next time (physical pixels).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct WindowPlace {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximised: bool,
    pub page: i32,
}

impl WindowPlace {
    /// Still on a connected screen (a monitor may have been unplugged since).
    pub fn on_screen(&self) -> bool {
        const MONITOR_DEFAULTTONULL: u32 = 0;
        if self.width < 200 || self.height < 200 {
            return false;
        }
        // The title bar's middle must be on some monitor.
        let pt = POINT { x: self.x + self.width as i32 / 2, y: self.y + 20 };
        unsafe { !MonitorFromPoint(pt, MONITOR_DEFAULTTONULL).is_null() }
    }
}

/// Per-user tray settings, in %APPDATA%\Plex Service\TraySettings.json.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct TraySettings {
    /// 0 auto, 1 light, 2 dark
    pub theme: i32,
    pub notify: bool,
    pub settings_window: Option<WindowPlace>,
    /// Look for a newer version of this app on GitHub once a day.
    pub check_app_updates: bool,
    pub last_app_update_check: Option<chrono::DateTime<chrono::Utc>>,
    /// The newest version already announced, so it's only announced once.
    pub app_update_announced: String,
}

impl Default for TraySettings {
    fn default() -> Self {
        TraySettings {
            theme: 0,
            notify: true,
            settings_window: None,
            check_app_updates: true,
            last_app_update_check: None,
            app_update_announced: String::new(),
        }
    }
}

impl TraySettings {
    fn path() -> PathBuf {
        win::roaming_app_data().join("Plex Service").join("TraySettings.json")
    }

    pub fn load() -> TraySettings {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn dark(&self) -> bool {
        match self.theme {
            1 => false,
            2 => true,
            _ => system_dark(),
        }
    }
}

/// Our notification identity exists once the installer's Start menu shortcut is there.
fn aumid_registered() -> bool {
    let program_data = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    program_data
        .join(r"Microsoft\Windows\Start Menu\Programs\Plex Service\Plex Media Server Service.lnk")
        .exists()
}

pub fn notify(title: &str, body: &str) {
    let title = title.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&title).body(&body).appname("Plex Media Server Service");
        if aumid_registered() {
            n.app_id(AUMID);
        }
        if let Err(e) = n.show() {
            log::debug!("Notification not shown: {e}");
        }
    });
}

/// Show a Yes/No question. True for Yes.
pub fn confirm(title: &str, text: &str) -> bool {
    let r = rfd::MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_buttons(rfd::MessageButtons::YesNo)
        .set_level(rfd::MessageLevel::Warning)
        .show();
    matches!(r, rfd::MessageDialogResult::Yes)
}

pub fn alert(title: &str, text: &str) {
    let _ = rfd::MessageDialog::new()
        .set_title(title)
        .set_description(text)
        .set_buttons(rfd::MessageButtons::Ok)
        .set_level(rfd::MessageLevel::Error)
        .show();
}

/// Put text on the clipboard. True if it worked.
pub fn copy_text(text: &str) -> bool {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    let wide: Vec<u16> = text.replace("\r\n", "\n").replace('\n', "\r\n").encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        // Another program may have the clipboard open for a moment.
        let mut opened = false;
        for _ in 0..10 {
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        if !opened {
            return false;
        }
        EmptyClipboard();
        let bytes = wide.len() * 2;
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if mem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(mem) as *mut u16;
        if ptr.is_null() {
            GlobalFree(mem);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(mem);
        let ok = !SetClipboardData(CF_UNICODETEXT, mem as _).is_null();
        if !ok {
            GlobalFree(mem);
        }
        CloseClipboard();
        ok
    }
}

/// Start this tray app again after `delay` (an automatic update closes it, and the new version
/// is in place by then). Uses a hidden command window that waits, then starts the app.
pub fn reopen_later(delay: std::time::Duration) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(exe) = std::env::current_exe() else { return };
    let secs = delay.as_secs().max(10);
    // "timeout" needs a console; ping waits about a second per try.
    let command = format!("ping -n {} 127.0.0.1 >nul & start \"\" \"{}\"", secs + 1, exe.display());
    let result = std::process::Command::new("cmd.exe")
        .arg("/c")
        .raw_arg(&command)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    match result {
        Ok(_) => log::info!("The tray app will reopen in about {secs} seconds."),
        Err(e) => log::warn!("Couldn't arrange for the tray app to reopen: {e}"),
    }
}
