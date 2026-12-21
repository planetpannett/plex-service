//! Installing new versions of this app by itself (Settings › General › "Install updates
//! automatically"): once a day at the maintenance time, when nobody is watching, the service
//! looks for a newer release on GitHub, downloads its Setup and runs it with `--quiet`.
//!
//! Setup then closes the tray apps, stops this service, upgrades and starts the service again.
//! It reinstalls the service with the account password it stored when it was last run by hand.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, TimeZone, Utc};
use pms_common::{EventKind, PlexState, VERSION};
use serde::{Deserialize, Serialize};

use crate::app_update;
use crate::state::{lock, read_json, write_json, Core};

const STATE_FILE: &str = "AppUpdate.json";
const VERSION_FILE: &str = "AppVersion.txt";
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const ERROR_ELEVATION_REQUIRED: i32 = 740;

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct UpdateState {
    /// Local date ("2026-12-21") of the last automatic check.
    last_check_day: String,
    /// Version Setup was started for and not yet seen running.
    pending_version: String,
    pending_since: Option<chrono::DateTime<Utc>>,
}

/// At start-up: say when this app has been updated, or when an automatic update didn't finish.
pub fn note_start(core: &Core) {
    let path = core.data_dir.join(VERSION_FILE);
    let before = std::fs::read_to_string(&path).unwrap_or_default().trim().to_string();
    if before != VERSION {
        if !before.is_empty() {
            log::info!("Plex Media Server Service was updated from {before} to {VERSION}.");
            core.push_event(EventKind::Update, "Plex Media Server Service updated", &format!("{before} → {VERSION}"));
        }
        let _ = std::fs::write(&path, VERSION);
    }
    let state_path = core.data_dir.join(STATE_FILE);
    let mut st: UpdateState = read_json(&state_path).unwrap_or_default();
    if !st.pending_version.is_empty() {
        if st.pending_version != VERSION {
            log::warn!("The automatic update to {} didn't finish; still running {VERSION}.", st.pending_version);
            core.push_event(
                EventKind::Update,
                "Automatic update didn't finish",
                &format!(
                    "Version {} couldn't be installed, so {VERSION} is still running. Install it from Settings › General to see why.",
                    st.pending_version
                ),
            );
        }
        st.pending_version.clear();
        st.pending_since = None;
        let _ = write_json(&state_path, &st);
    }
}

/// Called every minute by the Optimise scheduler.
pub fn tick(core: &Arc<Core>) {
    let settings = core.settings();
    if !settings.app_update_auto {
        return;
    }
    let (watching, busy, plex) = {
        let s = lock(&core.shared);
        (s.watching.unwrap_or(0), s.task.is_some() || s.app_updating, s.plex)
    };
    if watching > 0 || busy || matches!(plex, PlexState::Updating | PlexState::Starting | PlexState::Stopping) {
        return;
    }
    let now = Local::now();
    let (h, m) = settings.optimise.time();
    let Some(today) = now.date_naive().and_hms_opt(h, m, 0) else { return };
    let Some(slot) = Local.from_local_datetime(&today).earliest() else { return };
    if now < slot || (now - slot).num_hours() >= 3 {
        return;
    }
    let state_path = core.data_dir.join(STATE_FILE);
    let mut st: UpdateState = read_json(&state_path).unwrap_or_default();
    let day = now.date_naive().to_string();
    if st.last_check_day == day {
        return;
    }
    st.last_check_day = day;
    let _ = write_json(&state_path, &st);

    let release = match app_update::check() {
        Ok(Some(r)) => r,
        Ok(None) => {
            log::info!("Automatic update: {VERSION} is the newest version.");
            return;
        }
        Err(e) => {
            log::warn!("Automatic update: couldn't check GitHub: {e}");
            return;
        }
    };
    log::info!("Automatic update: version {} is available, downloading it.", release.version);
    let setup = match app_update::download(&release) {
        Ok(p) => p,
        Err(e) => {
            log::warn!("Automatic update: {e}");
            return;
        }
    };
    // Someone may have started watching while it downloaded.
    if lock(&core.shared).watching.unwrap_or(0) > 0 {
        log::info!("Automatic update: someone started watching, trying again tomorrow.");
        return;
    }

    core.update_shared(|s| s.app_updating = true);
    core.push_event(
        EventKind::Update,
        "Updating Plex Media Server Service",
        &format!("Installing version {}. Plex will be back in about a minute.", release.version),
    );
    st.pending_version = release.version.clone();
    st.pending_since = Some(Utc::now());
    let _ = write_json(&state_path, &st);
    // Let the tray apps see that an update is starting, so they reopen afterwards.
    std::thread::sleep(Duration::from_secs(15));

    log::info!("Automatic update: starting {} --quiet.", setup.display());
    match Command::new(&setup)
        .arg("--quiet")
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
    {
        Ok(_) => {}
        Err(e) => {
            let why = if e.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) {
                "the service's Windows account isn't an administrator, so it can't install updates".to_string()
            } else {
                e.to_string()
            };
            log::warn!("Automatic update: Setup didn't start: {why}");
            st.pending_version.clear();
            st.pending_since = None;
            let _ = write_json(&state_path, &st);
            core.update_shared(|s| s.app_updating = false);
            core.push_event(
                EventKind::Update,
                "Automatic update didn't start",
                &format!("Version {} wasn't installed: {why}. Install it from Settings › General.", release.version),
            );
        }
    }
}
