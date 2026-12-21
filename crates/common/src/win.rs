//! Small, safe wrappers over the Windows calls the apps need.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
};
use windows_sys::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
};
use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject};
use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW};

/// Null-terminated UTF-16 for Windows calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// UTF-16 buffer (stops at the first null) to String.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Null-terminated UTF-16 pointer to String.
///
/// # Safety
/// `ptr` must be null or point to a null-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

// ---------------------------------------------------------------- folders

fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
    let mut path: *mut u16 = std::ptr::null_mut();
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) };
    let result = if hr >= 0 && !path.is_null() {
        Some(PathBuf::from(unsafe { from_wide_ptr(path) }))
    } else {
        None
    };
    if !path.is_null() {
        unsafe { CoTaskMemFree(path as *const c_void) };
    }
    result
}

/// %LOCALAPPDATA% of the account this process runs as.
pub fn local_app_data() -> PathBuf {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
}

/// %APPDATA% of the account this process runs as.
pub fn roaming_app_data() -> PathBuf {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(local_app_data)
}

/// The service's own folder: settings, logs and history ("%LOCALAPPDATA%\Plex Service").
pub fn service_data_dir() -> PathBuf {
    local_app_data().join("Plex Service")
}

/// Free space on the drive holding `path`, in bytes.
pub fn disk_free(path: &std::path::Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut dir = path.to_path_buf();
    while !dir.exists() {
        if !dir.pop() {
            return None;
        }
    }
    let w = wide_os(dir.as_os_str());
    let mut free: u64 = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

/// Total size of the files under `path`.
pub fn dir_size(path: &std::path::Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

// ---------------------------------------------------------------- registry

pub enum Hive {
    CurrentUser,
    LocalMachine,
}

fn hive(h: Hive) -> HKEY {
    match h {
        Hive::CurrentUser => HKEY_CURRENT_USER,
        Hive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

const RRF_RT_REG_SZ: u32 = 0x0000_0002;
const RRF_RT_REG_EXPAND_SZ: u32 = 0x0000_0004;
const RRF_RT_REG_DWORD: u32 = 0x0000_0010;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;

pub fn reg_get_string(h: Hive, subkey: &str, value: &str) -> Option<String> {
    let key = hive(h);
    let sk = wide(subkey);
    let vn = wide(value);
    let mut size: u32 = 0;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let rc = unsafe {
        RegGetValueW(key, sk.as_ptr(), vn.as_ptr(), flags, std::ptr::null_mut(), std::ptr::null_mut(), &mut size)
    };
    if rc != 0 || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize / 2) + 1];
    let mut size2 = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            key,
            sk.as_ptr(),
            vn.as_ptr(),
            flags,
            std::ptr::null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size2,
        )
    };
    if rc != 0 {
        return None;
    }
    let s = from_wide(&buf);
    (!s.is_empty()).then_some(s)
}

pub fn reg_get_dword(h: Hive, subkey: &str, value: &str) -> Option<u32> {
    let sk = wide(subkey);
    let vn = wide(value);
    let mut data: u32 = 0;
    let mut size: u32 = 4;
    let rc = unsafe {
        RegGetValueW(
            hive(h),
            sk.as_ptr(),
            vn.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    (rc == 0).then_some(data)
}

/// Creates the key if needed.
pub fn reg_set_string(h: Hive, subkey: &str, value: &str, data: &str) -> bool {
    let sk = wide(subkey);
    let vn = wide(value);
    let d = wide(data);
    let rc = unsafe {
        RegSetKeyValueW(hive(h), sk.as_ptr(), vn.as_ptr(), REG_SZ, d.as_ptr() as *const c_void, (d.len() * 2) as u32)
    };
    rc == 0
}

pub fn reg_set_dword(h: Hive, subkey: &str, value: &str, data: u32) -> bool {
    let sk = wide(subkey);
    let vn = wide(value);
    let rc = unsafe {
        RegSetKeyValueW(hive(h), sk.as_ptr(), vn.as_ptr(), REG_DWORD, &data as *const u32 as *const c_void, 4)
    };
    rc == 0
}

pub fn reg_delete_value(h: Hive, subkey: &str, value: &str) -> bool {
    let sk = wide(subkey);
    let vn = wide(value);
    unsafe { RegDeleteKeyValueW(hive(h), sk.as_ptr(), vn.as_ptr()) == 0 }
}

// ---------------------------------------------------------------- processes

#[derive(Clone, Debug)]
pub struct ProcessInfo {
    pub pid: u32,
    /// File name, e.g. "Plex Media Server.exe"
    pub name: String,
}

pub fn list_processes() -> Vec<ProcessInfo> {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return out;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                out.push(ProcessInfo { pid: entry.th32ProcessID, name: from_wide(&entry.szExeFile) });
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    out
}

/// Processes whose file name matches (case-insensitive, ".exe" optional).
pub fn find_processes(name: &str) -> Vec<u32> {
    let want = name.trim_end_matches(".exe").to_ascii_lowercase();
    list_processes()
        .into_iter()
        .filter(|p| p.name.to_ascii_lowercase().trim_end_matches(".exe") == want)
        .map(|p| p.pid)
        .collect()
}

struct CloseCtx {
    pid: u32,
    sent: u32,
}

unsafe extern "system" fn close_enum(hwnd: HWND, lparam: LPARAM) -> i32 {
    const WM_CLOSE: u32 = 0x0010;
    let ctx = &mut *(lparam as *mut CloseCtx);
    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.pid && PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0 {
        ctx.sent += 1;
    }
    1
}

/// Ask a process to close by sending the standard Windows close request to its windows.
/// Returns how many windows were asked (0 = it has none we can reach).
pub fn post_close_to_windows(pid: u32) -> u32 {
    let mut ctx = CloseCtx { pid, sent: 0 };
    unsafe {
        EnumWindows(Some(close_enum), &mut ctx as *mut CloseCtx as LPARAM);
    }
    ctx.sent
}

const SYNCHRONIZE: u32 = 0x0010_0000;
const PROCESS_TERMINATE: u32 = 0x0001;

/// Wait for a process to exit. True if it has gone (or can't be found).
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    unsafe {
        let h: HANDLE = OpenProcess(SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true;
        }
        let rc = WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128) as u32);
        CloseHandle(h);
        rc == 0
    }
}

pub fn terminate(pid: u32) -> bool {
    unsafe {
        let h: HANDLE = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1) != 0;
        WaitForSingleObject(h, 5000);
        CloseHandle(h);
        ok
    }
}

/// Close nicely if possible, then force. True when it's gone.
pub fn close_or_kill(pid: u32, grace: Duration) -> bool {
    let start = Instant::now();
    if post_close_to_windows(pid) > 0 && wait_for_exit(pid, grace) {
        return true;
    }
    let _ = start;
    terminate(pid);
    wait_for_exit(pid, Duration::from_secs(10))
}

// ---------------------------------------------------------------- shell

/// Open a file, folder or web address with its default program.
pub fn shell_open(target: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    const SW_SHOWNORMAL: i32 = 1;
    let op = wide("open");
    let t = wide(target);
    let rc = unsafe {
        ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), t.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    rc as isize > 32
}

/// "1.41.3.9314" from the file's version resource.
pub fn file_version(path: &std::path::Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
    };
    let w = wide_os(path.as_os_str());
    unsafe {
        let mut dummy = 0u32;
        let size = GetFileVersionInfoSizeW(w.as_ptr(), &mut dummy);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(w.as_ptr(), 0, size, buf.as_mut_ptr() as *mut c_void) == 0 {
            return None;
        }
        let root = wide("\\");
        let mut info: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr() as *const c_void, root.as_ptr(), &mut info, &mut len) == 0 || info.is_null() {
            return None;
        }
        let fixed = &*(info as *const VS_FIXEDFILEINFO);
        Some(format!(
            "{}.{}.{}.{}",
            fixed.dwFileVersionMS >> 16,
            fixed.dwFileVersionMS & 0xFFFF,
            fixed.dwFileVersionLS >> 16,
            fixed.dwFileVersionLS & 0xFFFF
        ))
    }
}

/// A handle that is closed when dropped.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

// ---------------------------------------------------------------- tray exit signal

/// Setup sets this event to ask every running tray app (all users) to close before an upgrade.
pub const TRAY_EXIT_EVENT: &str = r"Global\PlexMediaServerServiceTrayExit";

/// Create (or open) the tray exit event so any signed-in user's tray can wait on it.
/// Needs to be called by an administrator or the service (creating Global\ names needs that).
pub fn create_tray_exit_event() -> Option<OwnedHandle> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::CreateEventW;
    // Everyone may wait on it; only admins and SYSTEM may set it.
    let sddl = wide("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100000;;;WD)");
    let mut sd: *mut c_void = std::ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut sd, std::ptr::null_mut()) == 0 {
            return None;
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let name = wide(TRAY_EXIT_EVENT);
        // Manual reset, so every tray sees it.
        let h = CreateEventW(&sa, 1, 0, name.as_ptr());
        LocalFree(sd as _);
        (!h.is_null()).then(|| OwnedHandle(h))
    }
}

/// For the tray: open the exit event if the service or Setup has created it.
pub fn open_tray_exit_event() -> Option<OwnedHandle> {
    use windows_sys::Win32::System::Threading::OpenEventW;
    let name = wide(TRAY_EXIT_EVENT);
    let h = unsafe { OpenEventW(SYNCHRONIZE, 0, name.as_ptr()) };
    (!h.is_null()).then(|| OwnedHandle(h))
}

/// True if the event is set (non-blocking).
pub fn event_is_set(h: &OwnedHandle) -> bool {
    unsafe { WaitForSingleObject(h.0, 0) == 0 }
}

pub fn set_event(h: &OwnedHandle, on: bool) {
    use windows_sys::Win32::System::Threading::{ResetEvent, SetEvent};
    unsafe {
        if on {
            SetEvent(h.0);
        } else {
            ResetEvent(h.0);
        }
    }
}

// ---------------------------------------------------------------- process CPU time

/// CPU time (user + kernel) a process has used so far, in 100-nanosecond units.
pub fn process_cpu_time(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut created: FILETIME = std::mem::zeroed();
        let mut exited: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let ok = GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(h);
        if !ok {
            return None;
        }
        let ft = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        Some(ft(&kernel) + ft(&user))
    }
}

// ---------------------------------------------------------------- stored secrets

/// Windows' protected store for secrets (LSA private data). "L$" keys can only be read on this
/// PC, by administrators and SYSTEM.
mod lsa {
    use super::wide;
    use windows_sys::Win32::Foundation::UNICODE_STRING;
    use windows_sys::Win32::Security::Authentication::Identity::{
        LsaClose, LsaFreeMemory, LsaNtStatusToWinError, LsaOpenPolicy, LsaRetrievePrivateData, LsaStorePrivateData,
        LSA_OBJECT_ATTRIBUTES,
    };

    const POLICY_GET_PRIVATE_INFORMATION: u32 = 0x0000_0004;
    const POLICY_CREATE_SECRET: u32 = 0x0000_0020;

    fn unicode(buf: &mut [u16]) -> UNICODE_STRING {
        // Length in bytes, without the terminating null.
        let chars = buf.len().saturating_sub(1);
        UNICODE_STRING {
            Length: (chars * 2) as u16,
            MaximumLength: (buf.len() * 2) as u16,
            Buffer: buf.as_mut_ptr(),
        }
    }

    fn error(status: i32) -> String {
        let code = unsafe { LsaNtStatusToWinError(status) };
        std::io::Error::from_raw_os_error(code as i32).to_string()
    }

    struct Policy(*mut core::ffi::c_void);

    impl Drop for Policy {
        fn drop(&mut self) {
            unsafe {
                LsaClose(self.0 as _);
            }
        }
    }

    fn open(access: u32) -> Result<Policy, String> {
        unsafe {
            let attrs: LSA_OBJECT_ATTRIBUTES = std::mem::zeroed();
            let mut handle = std::mem::zeroed();
            let status = LsaOpenPolicy(std::ptr::null(), &attrs, access, &mut handle);
            if status != 0 {
                return Err(error(status));
            }
            Ok(Policy(handle as _))
        }
    }

    /// Store `value` under `key`, or delete it when `value` is None.
    pub fn store(key: &str, value: Option<&str>) -> Result<(), String> {
        let policy = open(POLICY_CREATE_SECRET)?;
        let mut k = wide(key);
        let key_us = unicode(&mut k);
        let mut v = wide(value.unwrap_or(""));
        let value_us = unicode(&mut v);
        let data: *const UNICODE_STRING = if value.is_some() { &value_us } else { std::ptr::null() };
        let status = unsafe { LsaStorePrivateData(policy.0 as _, &key_us as *const UNICODE_STRING as *const _, data as *const _) };
        // Deleting one that isn't there (STATUS_OBJECT_NAME_NOT_FOUND) is fine.
        if status != 0 && !(value.is_none() && status as u32 == 0xC000_0034) {
            return Err(error(status));
        }
        Ok(())
    }

    pub fn read(key: &str) -> Option<String> {
        let policy = open(POLICY_GET_PRIVATE_INFORMATION).ok()?;
        let mut k = wide(key);
        let key_us = unicode(&mut k);
        let mut out: *mut UNICODE_STRING = std::ptr::null_mut();
        unsafe {
            let status = LsaRetrievePrivateData(
                policy.0 as _,
                &key_us as *const UNICODE_STRING as *const _,
                &mut out as *mut *mut UNICODE_STRING as *mut _,
            );
            if status != 0 || out.is_null() {
                return None;
            }
            let us = &*out;
            let len = (us.Length / 2) as usize;
            let text = if us.Buffer.is_null() {
                String::new()
            } else {
                String::from_utf16_lossy(std::slice::from_raw_parts(us.Buffer, len))
            };
            LsaFreeMemory(out as _);
            Some(text)
        }
    }
}

/// Key Setup keeps the service account's password under, so automatic updates can reinstall
/// the service without asking. Removed when the app is uninstalled.
pub const ACCOUNT_SECRET: &str = "L$PlexMediaServerServiceAccount";

/// Remember the service account and its password (administrators only).
pub fn store_account_secret(account: &str, password: &str) -> Result<(), String> {
    let text = serde_json::json!({ "Account": account, "Password": password }).to_string();
    lsa::store(ACCOUNT_SECRET, Some(&text))
}

/// (account, password) remembered by Setup.
pub fn read_account_secret() -> Option<(String, String)> {
    let text = lsa::read(ACCOUNT_SECRET)?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some((v["Account"].as_str()?.to_string(), v["Password"].as_str()?.to_string()))
}

pub fn delete_account_secret() -> Result<(), String> {
    lsa::store(ACCOUNT_SECRET, None)
}
