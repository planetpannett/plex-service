//! What's already on this PC.

use std::cmp::Ordering;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use pms_common::win::{self, from_wide, wide, Hive};
use windows_service::service::{ServiceAccess, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{MsiEnumRelatedProductsW, MsiGetProductInfoW};

/// Same upgrade code as every 1.x release, so Windows sees 2.0 as the same product.
pub const UPGRADE_CODE: &str = "{DAA483BB-C7E1-4C79-A4D6-3C2C4C3D9DAF}";

#[derive(Clone, Debug, Default)]
pub struct Existing {
    pub version: String,
    pub location: String,
}

pub fn installed_product() -> Option<Existing> {
    let upgrade = wide(UPGRADE_CODE);
    let mut buf = [0u16; 39];
    let rc = unsafe { MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, 0, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let code = from_wide(&buf);
    let get = |attr: &str| -> String {
        let c = wide(&code);
        let a = wide(attr);
        let mut len: u32 = 0;
        let mut empty = [0u16; 1];
        unsafe { MsiGetProductInfoW(c.as_ptr(), a.as_ptr(), empty.as_mut_ptr(), &mut len) };
        let mut out = vec![0u16; len as usize + 1];
        let mut len2 = out.len() as u32;
        let rc = unsafe { MsiGetProductInfoW(c.as_ptr(), a.as_ptr(), out.as_mut_ptr(), &mut len2) };
        if rc == 0 {
            from_wide(&out)
        } else {
            String::new()
        }
    };
    let version = get("VersionString");
    let mut location = get("InstallLocation");
    if location.is_empty() {
        // 2.x records it here; 1.x recorded it in the 32-bit registry.
        location = win::reg_get_string(Hive::LocalMachine, r"Software\Plex Service", "InstallDir64")
            .or_else(|| win::reg_get_string(Hive::LocalMachine, r"Software\Plex Service", "InstallDir"))
            .or_else(|| win::reg_get_string(Hive::LocalMachine, r"Software\WOW6432Node\Plex Service", "InstallDir"))
            .unwrap_or_default();
    }
    Some(Existing { version, location })
}

#[derive(Clone, Debug, Default)]
pub struct ServiceInfo {
    pub exists: bool,
    pub running: bool,
    pub account: String,
}

pub fn service_info() -> ServiceInfo {
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else {
        return ServiceInfo::default();
    };
    let Ok(service) =
        manager.open_service(pms_common::SERVICE_NAME, ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)
    else {
        return ServiceInfo::default();
    };
    let running = service
        .query_status()
        .map(|s| s.current_state != ServiceState::Stopped)
        .unwrap_or(false);
    let account = service
        .query_config()
        .ok()
        .and_then(|c| c.account_name)
        .map(|a| a.to_string_lossy().to_string())
        .unwrap_or_default();
    ServiceInfo { exists: true, running, account }
}

pub fn tray_count() -> usize {
    win::find_processes("PlexServiceTray").len()
}

/// People playing something right now, if a 2.x service can tell us.
pub fn watching() -> Option<u32> {
    pms_common::ipc::get_status(u64::MAX).ok().and_then(|s| s.watching)
}

pub fn plex_installed() -> Option<String> {
    for dir in [r"C:\Program Files\Plex\Plex Media Server", r"C:\Program Files (x86)\Plex\Plex Media Server"] {
        let exe = Path::new(dir).join("Plex Media Server.exe");
        if exe.is_file() {
            return Some(win::file_version(&exe).unwrap_or_else(|| "installed".into()));
        }
    }
    if let Some(folder) = win::reg_get_string(Hive::CurrentUser, pms_common::PLEX_REG_KEY, "InstallFolder") {
        let exe = Path::new(folder.trim()).join("Plex Media Server.exe");
        if exe.is_file() {
            return Some(win::file_version(&exe).unwrap_or_else(|| "installed".into()));
        }
    }
    None
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| -> Vec<u32> { v.split('.').map(|p| p.trim().parse().unwrap_or(0)).collect() };
    let (mut x, mut y) = (parse(a), parse(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    x.cmp(&y)
}

pub fn is_local_system(account: &str) -> bool {
    let a = account.trim().to_ascii_lowercase();
    a == "localsystem" || a == r"nt authority\system" || a == r".\localsystem"
}

/// Where the service account keeps its settings ("…\AppData\Local\Plex Service").
pub fn service_data_dir(account: &str) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::LookupAccountNameW;

    if account.trim().is_empty() || is_local_system(account) {
        let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        return Some(windir.join(r"System32\config\systemprofile\AppData\Local\Plex Service"));
    }
    let name = account.trim().trim_start_matches(".\\");
    let w = wide(name);
    unsafe {
        let mut sid_len = 0u32;
        let mut dom_len = 0u32;
        let mut sid_use = 0i32;
        LookupAccountNameW(
            std::ptr::null(),
            w.as_ptr(),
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
        if LookupAccountNameW(
            std::ptr::null(),
            w.as_ptr(),
            sid.as_mut_ptr() as *mut c_void,
            &mut sid_len,
            dom.as_mut_ptr(),
            &mut dom_len,
            &mut sid_use,
        ) == 0
        {
            return None;
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid.as_mut_ptr() as *mut c_void, &mut text) == 0 {
            return None;
        }
        let sid_text = win::from_wide_ptr(text);
        LocalFree(text as _);
        let profile = win::reg_get_string(
            Hive::LocalMachine,
            &format!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\{sid_text}"),
            "ProfileImagePath",
        )?;
        Some(PathBuf::from(profile).join(r"AppData\Local\Plex Service"))
    }
}

/// Windows' service tools accept ".\\name", but the installer's "log on as a service" step can't
/// look that up, so local accounts are written as "PC-NAME\\name".
pub fn full_account_name(account: &str) -> String {
    let a = account.trim();
    if is_local_system(a) {
        return "LocalSystem".into();
    }
    let computer = std::env::var("COMPUTERNAME").unwrap_or_else(|_| ".".into());
    if let Some(name) = a.strip_prefix(".\\") {
        format!("{computer}\\{name}")
    } else if !a.contains('\\') && !a.contains('@') {
        format!("{computer}\\{a}")
    } else {
        a.to_string()
    }
}

/// Default "run as" account: the service's current one, else whoever is running Setup.
pub fn default_account(service: &ServiceInfo) -> String {
    if !service.account.is_empty() {
        return full_account_name(&service.account);
    }
    let domain = std::env::var("USERDOMAIN").unwrap_or_else(|_| ".".into());
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!("{domain}\\{user}")
}

/// Check the account and password before installing, so a typo doesn't fail half-way.
pub fn check_logon(account: &str, password: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::Security::LogonUserW;
    const LOGON32_LOGON_NETWORK: u32 = 3;
    const LOGON32_PROVIDER_DEFAULT: u32 = 0;

    if is_local_system(account) {
        return Ok(());
    }
    if account.trim().is_empty() {
        return Err("Enter the Windows account to run Plex as.".into());
    }
    if password.is_empty() {
        return Err(format!("Enter the password for {}. Windows won't run a service as an account without it.", account.trim()));
    }
    let account = account.trim();
    let (domain, user) = match account.split_once('\\') {
        Some((d, u)) => (Some(d.to_string()), u.to_string()),
        None if account.contains('@') => (None, account.to_string()),
        None => (Some(".".to_string()), account.to_string()),
    };
    let u = wide(&user);
    let d = domain.as_deref().map(wide);
    let p = wide(password);
    let mut token: HANDLE = std::ptr::null_mut();
    let ok = unsafe {
        LogonUserW(
            u.as_ptr(),
            d.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null()),
            p.as_ptr(),
            LOGON32_LOGON_NETWORK,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    if ok != 0 {
        unsafe { CloseHandle(token) };
        return Ok(());
    }
    match unsafe { GetLastError() } {
        // Right password, but this kind of sign-in isn't allowed for the account: fine for a service.
        1385 => Ok(()),
        1326 => Err("That user name or password isn't right.".into()),
        1327 | 1331 => Err("That account can't sign in (it may be disabled or restricted).".into()),
        1330 => Err("That account's password has expired.".into()),
        1909 => Err("That account is locked out.".into()),
        e => Err(format!(
            "Windows couldn't check that account: {}",
            std::io::Error::from_raw_os_error(e as i32)
        )),
    }
}
