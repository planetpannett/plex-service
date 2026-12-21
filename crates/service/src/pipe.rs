//! The named pipe the tray app talks to.
//!
//! Anyone signed in to this PC can read the status. Changing anything needs one of:
//! an administrator (even when not elevated), the service's own account, SYSTEM, or a
//! member of the local "Plex Service Administrators" group. Connections from other PCs
//! are refused.

use std::ffi::c_void;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::Arc;

use chrono::Utc;
use pms_common::ipc::{Request, Response, PIPE_NAME};
use pms_common::win::{wide, OwnedHandle};
use pms_common::ADMIN_GROUP;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, IsWellKnownSid, LookupAccountNameW, RevertToSelf, SECURITY_ATTRIBUTES,
    TOKEN_GROUPS, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, ImpersonateNamedPipeClient,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken};

use crate::state::{lock, Core};
use crate::monitor::MonitorCmd;
use crate::plex::{self, PlexCmd, StopReason};

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const PIPE_TYPE_BYTE: u32 = 0;
const PIPE_READMODE_BYTE: u32 = 0;
const PIPE_WAIT: u32 = 0;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const ERROR_PIPE_CONNECTED: u32 = 535;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: i32 = 1;
const TOKEN_GROUPS_CLASS: i32 = 2;
const WIN_LOCAL_SYSTEM_SID: i32 = 22;
const WIN_BUILTIN_ADMINISTRATORS_SID: i32 = 26;
const MAX_REQUEST: u64 = 4 * 1024 * 1024;

/// SYSTEM, Administrators and the service account: full access. Signed-in users: read and write
/// data only (they can't create pipe instances of their own).
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012018B;;;AU)";

struct SecurityAttributes {
    sa: SECURITY_ATTRIBUTES,
}

impl SecurityAttributes {
    fn new() -> Option<SecurityAttributes> {
        let sddl = wide(PIPE_SDDL);
        let mut sd: *mut c_void = std::ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, std::ptr::null_mut())
        };
        if ok == 0 {
            return None;
        }
        Some(SecurityAttributes {
            sa: SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            },
        })
    }
}

impl Drop for SecurityAttributes {
    fn drop(&mut self) {
        unsafe { LocalFree(self.sa.lpSecurityDescriptor as _) };
    }
}

pub fn spawn(core: Arc<Core>) {
    std::thread::Builder::new()
        .name("pipe".into())
        .spawn(move || serve(core))
        .expect("couldn't start the pipe thread");
}

fn serve(core: Arc<Core>) {
    let Some(sa) = SecurityAttributes::new() else {
        log::error!("Couldn't set up the tray connection's security; the tray app won't be able to connect.");
        return;
    };
    let name = wide(PIPE_NAME);
    let mut first = true;
    loop {
        let mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let h: HANDLE = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &sa.sa,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            log::error!(
                "Couldn't open the tray connection: {}",
                std::io::Error::from_raw_os_error(err as i32)
            );
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        }
        first = false;
        let connected = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if !connected {
            unsafe { CloseHandle(h) };
            continue;
        }
        let core = core.clone();
        let handle = OwnedHandle(h);
        std::thread::spawn(move || {
            let raw = handle.0;
            std::mem::forget(handle);
            // The File now owns the handle and closes it.
            let file = unsafe { std::fs::File::from_raw_handle(raw as _) };
            if let Err(e) = handle_client(&core, &file) {
                log::debug!("Tray connection: {e}");
            }
            unsafe {
                FlushFileBuffers(file.as_raw_handle() as HANDLE);
                DisconnectNamedPipe(file.as_raw_handle() as HANDLE);
            }
        });
    }
}

fn handle_client(core: &Arc<Core>, file: &std::fs::File) -> std::io::Result<()> {
    let mut line = String::new();
    BufReader::new(file.take(MAX_REQUEST)).read_line(&mut line)?;
    let response = match serde_json::from_str::<Request>(line.trim()) {
        Ok(request) => {
            let can_manage = caller_can_manage(file.as_raw_handle() as HANDLE);
            if request.changes_something() && !can_manage {
                Response::Denied
            } else {
                dispatch(core, request, can_manage)
            }
        }
        Err(e) => Response::Error { message: format!("bad request: {e}") },
    };
    let mut out = serde_json::to_string(&response).unwrap_or_else(|_| r#"{"type":"Error","message":"?"}"#.into());
    out.push('\n');
    let mut w = file;
    w.write_all(out.as_bytes())
}

fn dispatch(core: &Arc<Core>, request: Request, can_manage: bool) -> Response {
    let ok_or = |r: Result<(), String>| match r {
        Ok(()) => Response::Ok,
        Err(message) => Response::Error { message },
    };
    match request {
        Request::Status { since } => Response::Status { status: Box::new(core.status(since, can_manage)) },
        Request::GetSettings => {
            let mut settings = core.settings();
            // Only people who can change the settings see the Home Assistant password.
            if !can_manage && !settings.notifications.mqtt_password.is_empty() {
                settings.notifications.mqtt_password = "********".into();
            }
            Response::Settings { settings }
        }
        Request::SetSettings { settings } => ok_or(core.save_settings(settings)),
        Request::Start => {
            log::info!("Start requested from the tray.");
            core.send_plex(PlexCmd::Start);
            Response::Ok
        }
        Request::Stop => {
            log::info!("Stop requested from the tray.");
            core.send_plex(PlexCmd::Stop { reason: StopReason::User, done: None });
            Response::Ok
        }
        Request::Restart => {
            log::info!("Restart requested from the tray.");
            core.send_plex(PlexCmd::Restart { reason: StopReason::UserRestart });
            Response::Ok
        }
        Request::StartAux { name } => {
            core.send_plex(PlexCmd::StartAux(name));
            Response::Ok
        }
        Request::StopAux { name } => {
            core.send_plex(PlexCmd::StopAux(name));
            Response::Ok
        }
        Request::GetLog { lines } => Response::Text {
            text: pms_common::logger::tail(&core.data_dir, crate::LOG_PREFIX, lines.clamp(10, 20_000)),
        },
        Request::GetWebLink => Response::Text { text: web_link() },
        Request::GetDataFolder => Response::Text { text: plex::data_dir().to_string_lossy().to_string() },
        Request::CheckRemoteAccess => {
            core.send_monitor(MonitorCmd::CheckNow);
            Response::Ok
        }
        Request::RetryRemoteAccess => {
            core.send_monitor(MonitorCmd::RetryNow);
            Response::Ok
        }
        Request::GetRemoteHistory { days } => {
            let from = Utc::now() - chrono::Duration::days(days.clamp(1, 365) as i64);
            let outages = lock(&core.remote_outages)
                .iter()
                .filter(|o| o.end.unwrap_or_else(Utc::now) >= from)
                .cloned()
                .collect();
            Response::RemoteHistory { outages }
        }
        Request::GetPlexOutages { days } => Response::PlexOutages { outages: core.plex_outages(days) },
        Request::GetOptimiseInfo => Response::OptimiseInfo { info: Box::new(crate::optimise::info(core)) },
        Request::RunOptimise { task } => ok_or(crate::optimise::start(core, vec![task], "Manual")),
        Request::RestoreBackup { name } => ok_or(crate::optimise::restore(core, &name)),
        Request::InstallPlexUpdate => {
            let version = lock(&core.shared).plex_update.clone();
            match version {
                Some(v) => ok_or(crate::optimise::install_plex_update(core, &v, "asked for from the tray")),
                None => Response::Error { message: "There's no Plex update to install.".into() },
            }
        }
        Request::ClearRemoteHistory => {
            core.clear_remote_outages();
            Response::Ok
        }
        Request::CheckPlexUpdate => {
            core.send_monitor(MonitorCmd::CheckPlexUpdate);
            Response::Ok
        }
        Request::TestNotifications { notifications } => match crate::notify::test(core, &notifications) {
            Ok(text) => Response::Text { text },
            Err(message) => Response::Error { message },
        },
    }
}

/// Where "Open Plex" should go: the claim page for a server that isn't set up yet.
fn web_link() -> String {
    if plex::token().is_none() {
        let data = plex::data_dir();
        if let Ok(url) = std::fs::read_to_string(data.join(".claimURL")) {
            let url = url.trim();
            if !url.is_empty() {
                return url.to_string();
            }
        }
        let setup = data.join("Setup Plex.html");
        if setup.exists() {
            return setup.to_string_lossy().to_string();
        }
    }
    "http://localhost:32400/web".to_string()
}

// ---------------------------------------------------------------- who is calling

fn token_info(token: HANDLE, class: i32) -> Option<Vec<u64>> {
    unsafe {
        let mut len = 0u32;
        GetTokenInformation(token, class, std::ptr::null_mut(), 0, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if GetTokenInformation(token, class, buf.as_mut_ptr() as *mut c_void, len, &mut len) == 0 {
            return None;
        }
        Some(buf)
    }
}

fn admin_group_sid() -> Option<Vec<u8>> {
    unsafe {
        let name = wide(ADMIN_GROUP);
        let mut sid_len = 0u32;
        let mut dom_len = 0u32;
        let mut sid_use = 0i32;
        LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut sid_len,
            std::ptr::null_mut(),
            &mut dom_len,
            &mut sid_use,
        );
        if sid_len == 0 {
            return None;
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut dom = vec![0u16; dom_len.max(1) as usize];
        let ok = LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr() as *mut c_void,
            &mut sid_len,
            dom.as_mut_ptr(),
            &mut dom_len,
            &mut sid_use,
        );
        (ok != 0).then_some(sid)
    }
}

fn caller_can_manage(pipe: HANDLE) -> bool {
    unsafe {
        if ImpersonateNamedPipeClient(pipe) == 0 {
            return false;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
        RevertToSelf();
        if opened == 0 {
            return false;
        }
        let token = OwnedHandle(token);
        token_can_manage(token.0)
    }
}

unsafe fn token_can_manage(token: HANDLE) -> bool {
    let Some(user_buf) = token_info(token, TOKEN_USER_CLASS) else { return false };
    let user = &*(user_buf.as_ptr() as *const TOKEN_USER);
    let user_sid = user.User.Sid;
    if IsWellKnownSid(user_sid, WIN_LOCAL_SYSTEM_SID) != 0 {
        return true;
    }

    // The service's own account.
    let mut own: HANDLE = std::ptr::null_mut();
    if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own) != 0 {
        let own = OwnedHandle(own);
        if let Some(own_buf) = token_info(own.0, TOKEN_USER_CLASS) {
            let own_user = &*(own_buf.as_ptr() as *const TOKEN_USER);
            if EqualSid(user_sid, own_user.User.Sid) != 0 {
                return true;
            }
        }
    }

    // Administrators (including the "deny only" copy a non-elevated admin has) or the group.
    let Some(groups_buf) = token_info(token, TOKEN_GROUPS_CLASS) else { return false };
    let groups = &*(groups_buf.as_ptr() as *const TOKEN_GROUPS);
    let list = std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize);
    let plex_admins = admin_group_sid();
    for g in list {
        if IsWellKnownSid(g.Sid, WIN_BUILTIN_ADMINISTRATORS_SID) != 0 {
            return true;
        }
        if let Some(sid) = &plex_admins {
            if EqualSid(g.Sid, sid.as_ptr() as *mut c_void) != 0 {
                return true;
            }
        }
    }
    false
}
