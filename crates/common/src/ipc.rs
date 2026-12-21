//! How the tray app (and Setup) talk to the service: a local named pipe, one JSON request
//! and one JSON reply per connection, each on a single line.
//!
//! Replaces 1.x's WCF on port 8787. The pipe only accepts connections from this PC, and
//! Windows tells the service who is calling, so it can decide who gets full control.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::model::{OptimiseInfo, OptimiseTask, PlexOutage, RemoteOutage, StatusInfo};
use crate::settings::{NotificationSettings, Settings};
use crate::win::wide;

pub const PIPE_NAME: &str = r"\\.\pipe\PlexMediaServerService";

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "cmd")]
pub enum Request {
    /// Current status, plus any events after `since`.
    Status { since: u64 },
    GetSettings,
    SetSettings { settings: Settings },
    Start,
    Stop,
    Restart,
    StartAux { name: String },
    StopAux { name: String },
    /// The last `lines` lines of the service log.
    GetLog { lines: usize },
    /// Address to open Plex in a browser (the claim page for a new server).
    GetWebLink,
    /// Plex's data folder.
    GetDataFolder,
    CheckRemoteAccess,
    RetryRemoteAccess,
    GetRemoteHistory { days: u32 },
    GetPlexOutages { days: u32 },
    GetOptimiseInfo,
    RunOptimise { task: OptimiseTask },
    RestoreBackup { name: String },
    /// Install the Plex update Plex has found.
    InstallPlexUpdate,
    /// Look for a Plex update now.
    CheckPlexUpdate,
    /// Forget remote access drops that have ended.
    ClearRemoteHistory,
    /// Send a test notification to Home Assistant with these (maybe unsaved) settings.
    TestNotifications { notifications: NotificationSettings },
}

impl Request {
    /// Needs full control (everything else is read-only).
    pub fn changes_something(&self) -> bool {
        !matches!(
            self,
            Request::Status { .. }
                | Request::GetSettings
                | Request::GetLog { .. }
                | Request::GetWebLink
                | Request::GetDataFolder
                | Request::GetRemoteHistory { .. }
                | Request::GetPlexOutages { .. }
                | Request::GetOptimiseInfo
                | Request::CheckRemoteAccess
                | Request::CheckPlexUpdate
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type")]
pub enum Response {
    Ok,
    Error { message: String },
    /// The caller isn't allowed to change anything.
    Denied,
    Status { status: Box<StatusInfo> },
    Settings { settings: Settings },
    Text { text: String },
    RemoteHistory { outages: Vec<RemoteOutage> },
    PlexOutages { outages: Vec<PlexOutage> },
    OptimiseInfo { info: Box<OptimiseInfo> },
}

#[derive(Debug)]
pub enum ClientError {
    /// The service isn't running (or isn't 2.x).
    NotRunning,
    Io(String),
    Denied,
    Service(String),
    Unexpected,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning => write!(f, "The Plex Media Server service isn't running."),
            ClientError::Io(e) => write!(f, "Couldn't talk to the service: {e}"),
            ClientError::Denied => write!(
                f,
                "Only administrators and members of 'Plex Service Administrators' can do that."
            ),
            ClientError::Service(e) => write!(f, "{e}"),
            ClientError::Unexpected => write!(f, "The service sent an unexpected reply."),
        }
    }
}

/// Send one request and wait for the reply.
pub fn call(request: &Request) -> Result<Response, ClientError> {
    use windows_sys::Win32::Foundation::{GetLastError, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::CreateFileW;
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PIPE_BUSY: u32 = 231;
    // Identification only: the service can see who is calling but can't act as them.
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    const SECURITY_IDENTIFICATION: u32 = 1 << 16;

    let name = wide(PIPE_NAME);
    let mut attempts = 0;
    let handle = loop {
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            break h;
        }
        let err = unsafe { GetLastError() };
        attempts += 1;
        match err {
            ERROR_FILE_NOT_FOUND => return Err(ClientError::NotRunning),
            ERROR_PIPE_BUSY if attempts < 5 => unsafe {
                WaitNamedPipeW(name.as_ptr(), 2000);
            },
            _ => {
                return Err(ClientError::Io(std::io::Error::from_raw_os_error(err as i32).to_string()))
            }
        }
    };

    // The pipe handle behaves like a file for reading and writing.
    let file = unsafe { std::fs::File::from_raw_handle(handle as _) };
    let mut line = serde_json::to_string(request).map_err(|e| ClientError::Io(e.to_string()))?;
    line.push('\n');
    (&file)
        .write_all(line.as_bytes())
        .map_err(|e| ClientError::Io(e.to_string()))?;

    let mut reader = BufReader::new(&file);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|e| ClientError::Io(e.to_string()))?;
    if reply.trim().is_empty() {
        return Err(ClientError::Io("no reply".into()));
    }
    match serde_json::from_str::<Response>(reply.trim()) {
        Ok(Response::Denied) => Err(ClientError::Denied),
        Ok(Response::Error { message }) => Err(ClientError::Service(message)),
        Ok(r) => Ok(r),
        Err(e) => Err(ClientError::Io(format!("unreadable reply: {e}"))),
    }
}

/// Convenience: send a request that only needs "done".
pub fn call_ok(request: &Request) -> Result<(), ClientError> {
    call(request).map(|_| ())
}

pub fn get_status(since: u64) -> Result<StatusInfo, ClientError> {
    match call(&Request::Status { since })? {
        Response::Status { status } => Ok(*status),
        _ => Err(ClientError::Unexpected),
    }
}

pub fn get_settings() -> Result<Settings, ClientError> {
    match call(&Request::GetSettings)? {
        Response::Settings { settings } => Ok(settings),
        _ => Err(ClientError::Unexpected),
    }
}

pub fn get_text(request: &Request) -> Result<String, ClientError> {
    match call(request)? {
        Response::Text { text } => Ok(text),
        _ => Err(ClientError::Unexpected),
    }
}

/// Wait up to `timeout` for the pipe to exist (the service has started).
pub fn wait_for_service(timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        if get_status(u64::MAX).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}
