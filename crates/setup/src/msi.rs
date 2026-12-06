//! Runs the packed .msi with Setup's own progress screen instead of Windows Installer's dialogs.

use std::ffi::c_void;
use std::path::Path;
use std::sync::Mutex;

use pms_common::win::{from_wide_ptr, wide};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    MsiEnableLogW, MsiInstallProductW, MsiSetExternalUIW, MsiSetInternalUI,
};

type Report = Box<dyn Fn(f32, String) + Send>;

#[derive(Default)]
struct Progress {
    total: i64,
    done: i64,
    forward: bool,
    last_error: String,
}

static REPORT: Mutex<Option<Report>> = Mutex::new(None);
static STATE: Mutex<Option<Progress>> = Mutex::new(None);

const INSTALLMESSAGE_FATALEXIT: u32 = 0x0000_0000;
const INSTALLMESSAGE_ERROR: u32 = 0x0100_0000;
const INSTALLMESSAGE_WARNING: u32 = 0x0200_0000;
const INSTALLMESSAGE_FILESINUSE: u32 = 0x0500_0000;
const INSTALLMESSAGE_ACTIONSTART: u32 = 0x0800_0000;
const INSTALLMESSAGE_PROGRESS: u32 = 0x0A00_0000;

const IDOK: i32 = 1;
const IDCANCEL: i32 = 2;
const IDABORT: i32 = 3;
const IDIGNORE: i32 = 5;
const IDNO: i32 = 7;

fn report(fraction: f32, text: String) {
    if let Ok(r) = REPORT.lock() {
        if let Some(f) = r.as_ref() {
            f(fraction, text);
        }
    }
}

/// "1: 2 2: 1234 3: 0" → [2, 1234, 0]
fn fields(text: &str) -> Vec<i64> {
    let mut out = Vec::new();
    let mut tokens = text.split_whitespace();
    while let Some(t) = tokens.next() {
        if t.ends_with(':') {
            if let Some(v) = tokens.next() {
                out.push(v.parse().unwrap_or(0));
            }
        }
    }
    out
}

unsafe extern "system" fn ui_handler(_ctx: *mut c_void, message_type: u32, message: *const u16) -> i32 {
    let kind = message_type & 0xFF00_0000;
    let buttons = message_type & 0x0000_000F;
    let text = from_wide_ptr(message);
    match kind {
        INSTALLMESSAGE_PROGRESS => {
            let f = fields(&text);
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let p = st.get_or_insert_with(Progress::default);
            match f.first().copied() {
                Some(0) => {
                    p.total = f.get(1).copied().unwrap_or(0);
                    p.forward = f.get(2).copied().unwrap_or(0) == 0;
                    p.done = if p.forward { 0 } else { p.total };
                }
                Some(2) => {
                    let n = f.get(1).copied().unwrap_or(0);
                    p.done = if p.forward { p.done + n } else { p.done - n };
                }
                Some(3) => p.total += f.get(1).copied().unwrap_or(0),
                _ => {}
            }
            let frac = if p.total > 0 { (p.done as f32 / p.total as f32).clamp(0.0, 1.0) } else { 0.0 };
            drop(st);
            report(frac, String::new());
            IDOK
        }
        INSTALLMESSAGE_ACTIONSTART => {
            // "Action 10:15:02: InstallFiles. Copying new files"
            let desc = text.splitn(2, ". ").nth(1).unwrap_or("").trim().to_string();
            if !desc.is_empty() {
                report(-1.0, desc);
            }
            IDOK
        }
        INSTALLMESSAGE_ERROR | INSTALLMESSAGE_FATALEXIT | INSTALLMESSAGE_WARNING => {
            log::warn!("Windows Installer: {text}");
            if kind != INSTALLMESSAGE_WARNING {
                let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
                st.get_or_insert_with(Progress::default).last_error = text.clone();
            }
            // No one to ask: take the safe answer for each kind of question.
            match buttons {
                0 | 1 => IDOK,  // OK, OK/Cancel
                2 => IDABORT,   // Abort/Retry/Ignore
                3 => IDCANCEL,  // Yes/No/Cancel
                4 => IDNO,      // Yes/No
                5 => IDCANCEL,  // Retry/Cancel
                _ => 0,
            }
        }
        // Setup has already closed the tray apps and stopped the service.
        INSTALLMESSAGE_FILESINUSE => IDIGNORE,
        _ => 0,
    }
}

pub struct Outcome {
    pub code: u32,
    pub last_error: String,
}

impl Outcome {
    pub fn ok(&self) -> bool {
        self.code == 0 || self.code == 3010 || self.code == 1641
    }

    pub fn describe(&self) -> String {
        let base = match self.code {
            0 => "Installed.".to_string(),
            3010 | 1641 => "Installed. Windows needs a restart to finish.".to_string(),
            1602 => "The install was cancelled.".to_string(),
            1618 => "Another installation is already running. Try again when it has finished.".to_string(),
            1625 | 1643 => "Windows policy stopped the install.".to_string(),
            1638 => "Another version of the product is already installed.".to_string(),
            c => format!("Windows Installer error {c}."),
        };
        if self.last_error.is_empty() || self.ok() {
            base
        } else {
            format!("{base} {}", self.last_error.trim())
        }
    }
}

/// Quote a property value for the msiexec command line.
pub fn prop(name: &str, value: &str) -> String {
    format!("{name}=\"{}\"", value.replace('"', "\"\""))
}

pub fn install(msi: &Path, command_line: &str, log_file: &Path, on_progress: Report) -> Outcome {
    *REPORT.lock().unwrap_or_else(|e| e.into_inner()) = Some(on_progress);
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Progress::default());

    const INSTALLUILEVEL_NONE: i32 = 2;
    // Error, warning, user, info, files in use, out of disk, action start, progress, fatal.
    const UI_FILTER: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x20 | 0x80 | 0x100 | 0x400;
    // Everything useful, like msiexec /l*v.
    const LOG_MODE: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x1000;

    let path = wide(&msi.to_string_lossy());
    let cmd = wide(command_line);
    let log = wide(&log_file.to_string_lossy());
    let code = unsafe {
        MsiSetInternalUI(INSTALLUILEVEL_NONE as _, std::ptr::null_mut());
        MsiSetExternalUIW(Some(ui_handler), UI_FILTER, std::ptr::null());
        MsiEnableLogW(LOG_MODE as _, log.as_ptr(), 0);
        MsiInstallProductW(path.as_ptr(), cmd.as_ptr())
    };
    let last_error = STATE
        .lock()
        .ok()
        .and_then(|s| s.as_ref().map(|p| p.last_error.clone()))
        .unwrap_or_default();
    *REPORT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Outcome { code, last_error }
}
