//! Network drive mappings made before Plex starts.

use std::time::Duration;

use pms_common::win::wide;
use pms_common::{DriveMap, Settings};
use windows_sys::Win32::NetworkManagement::WNet::{WNetAddConnection2W, WNetCancelConnection2W, NETRESOURCEW};

const RESOURCETYPE_DISK: u32 = 1;

fn map_once(map: &DriveMap) -> Result<(), String> {
    let drive = map.drive().ok_or_else(|| format!("'{}' isn't a drive letter", map.drive_letter))?;
    let share = map.share_name.trim();
    if share.is_empty() {
        return Err("no share given".into());
    }
    let mut local = wide(&drive);
    let mut remote = wide(share);
    unsafe {
        // Drop any old or broken mapping on that letter first.
        WNetCancelConnection2W(local.as_ptr(), 0, 1);
        let mut res: NETRESOURCEW = std::mem::zeroed();
        res.dwType = RESOURCETYPE_DISK;
        res.lpLocalName = local.as_mut_ptr();
        res.lpRemoteName = remote.as_mut_ptr();
        let rc = WNetAddConnection2W(&res, std::ptr::null(), std::ptr::null(), 0);
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc as i32).to_string());
        }
    }
    Ok(())
}

/// Map one share, retrying as the settings say.
fn map_with_retries(map: &DriveMap, settings: &Settings) -> bool {
    let attempts = if settings.auto_remount { settings.auto_remount_count.max(1) } else { 1 };
    for attempt in 1..=attempts {
        match map_once(map) {
            Ok(()) => {
                log::info!("Mapped {} to {}.", map.share_name, map.drive_letter);
                return true;
            }
            Err(e) => {
                let left = attempts - attempt;
                log::warn!(
                    "Couldn't map {} to {}: {e}{}",
                    map.share_name,
                    map.drive_letter,
                    if left > 0 { format!(" ({left} more attempts)") } else { String::new() }
                );
                if left > 0 {
                    std::thread::sleep(Duration::from_secs(settings.auto_remount_delay.max(0) as u64));
                }
            }
        }
    }
    false
}

/// Map every drive, even if an earlier one fails. Returns the shares that failed.
pub fn map_all(settings: &Settings) -> Vec<String> {
    if settings.drive_maps.is_empty() {
        return Vec::new();
    }
    log::info!("Mapping network drives.");
    settings
        .drive_maps
        .iter()
        .filter(|m| !map_with_retries(m, settings))
        .map(|m| format!("{} → {}", m.drive_letter, m.share_name))
        .collect()
}
