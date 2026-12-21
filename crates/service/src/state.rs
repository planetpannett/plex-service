//! State shared by every part of the service.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use pms_common::{
    format_duration, AuxStatus, EventKind, PlexOutage, PlexState, RemoteOutage, RemoteStatus, SessionInfo, Settings,
    StatusInfo, TrayEvent, VERSION,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::plex::PlexCmd;

/// Lock that keeps working even if a thread panicked while holding it.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default, Clone)]
pub struct Shared {
    pub plex: PlexState,
    pub plex_installed: bool,
    pub plex_exe: Option<PathBuf>,
    pub running_since: Option<DateTime<Utc>>,
    pub plex_version: String,
    pub remote: RemoteStatus,
    pub aux: Vec<AuxStatus>,
    pub watching: Option<u32>,
    pub task: Option<String>,
    pub sessions: Vec<SessionInfo>,
    /// Extra detail while starting (waiting for library folders).
    pub note: Option<String>,
    pub plex_update: Option<String>,
    pub plex_update_checked: Option<DateTime<Utc>>,
    pub plex_update_note: String,
    /// Installing a new version of this app (the tray reopens itself afterwards).
    pub app_updating: bool,
    /// Home Assistant (MQTT) connection, for the Notifications page.
    pub mqtt_status: String,
    pub mqtt_ok: Option<bool>,
}

pub struct Core {
    /// %LOCALAPPDATA%\Plex Service of the service account.
    pub data_dir: PathBuf,
    settings: Mutex<Settings>,
    pub shared: Mutex<Shared>,
    plex_tx: Mutex<Option<Sender<PlexCmd>>>,
    monitor_tx: Mutex<Option<Sender<crate::monitor::MonitorCmd>>>,
    notify_tx: Mutex<Option<Sender<crate::notify::NotifyMsg>>>,
    events: Mutex<(u64, Vec<TrayEvent>)>,
    plex_outages: Mutex<Vec<PlexOutage>>,
    pub remote_outages: Mutex<Vec<RemoteOutage>>,
    /// Plex's library folders, remembered from when Plex last ran (it can't be asked while stopped).
    library_folders: Mutex<Vec<String>>,
}

const SETTINGS_FILE: &str = "Settings.json";
const PLEX_HISTORY_FILE: &str = "PlexOutageHistory.json";
pub const REMOTE_HISTORY_FILE: &str = "RemoteAccessHistory.json";
const PLEX_HISTORY_DAYS: i64 = 90;
const LIBRARY_FOLDERS_FILE: &str = "LibraryFolders.json";
const PLEX_VERSION_FILE: &str = "PlexVersion.txt";

impl Core {
    pub fn new(data_dir: PathBuf) -> Arc<Core> {
        let _ = std::fs::create_dir_all(&data_dir);
        let settings = load_settings(&data_dir);
        let plex_outages: Vec<PlexOutage> = read_json(&data_dir.join(PLEX_HISTORY_FILE)).unwrap_or_default();
        let remote_outages: Vec<RemoteOutage> =
            read_json(&data_dir.join(REMOTE_HISTORY_FILE)).unwrap_or_default();
        let library_folders: Vec<String> = read_json(&data_dir.join(LIBRARY_FOLDERS_FILE)).unwrap_or_default();
        Arc::new(Core {
            data_dir,
            settings: Mutex::new(settings),
            shared: Mutex::new(Shared::default()),
            plex_tx: Mutex::new(None),
            monitor_tx: Mutex::new(None),
            notify_tx: Mutex::new(None),
            events: Mutex::new((0, Vec::new())),
            plex_outages: Mutex::new(plex_outages),
            remote_outages: Mutex::new(remote_outages),
            library_folders: Mutex::new(library_folders),
        })
    }

    // ------------------------------------------------------------ settings

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn save_settings(&self, settings: Settings) -> Result<(), String> {
        let settings = settings.sanitised();
        write_json_text(&self.data_dir.join(SETTINGS_FILE), &settings.to_json())
            .map_err(|e| format!("Couldn't save the settings: {e}"))?;
        *lock(&self.settings) = settings;
        log::info!("Settings saved.");
        self.send_plex(PlexCmd::SettingsChanged);
        self.send_notify(crate::notify::NotifyMsg::SettingsChanged);
        Ok(())
    }

    // ------------------------------------------------------------ channels

    pub fn set_plex_sender(&self, tx: Sender<PlexCmd>) {
        *lock(&self.plex_tx) = Some(tx);
    }

    pub fn set_monitor_sender(&self, tx: Sender<crate::monitor::MonitorCmd>) {
        *lock(&self.monitor_tx) = Some(tx);
    }

    pub fn set_notify_sender(&self, tx: Sender<crate::notify::NotifyMsg>) {
        *lock(&self.notify_tx) = Some(tx);
    }

    pub fn send_notify(&self, msg: crate::notify::NotifyMsg) -> bool {
        lock(&self.notify_tx).as_ref().map(|tx| tx.send(msg).is_ok()).unwrap_or(false)
    }

    pub fn send_plex(&self, cmd: PlexCmd) -> bool {
        lock(&self.plex_tx).as_ref().map(|tx| tx.send(cmd).is_ok()).unwrap_or(false)
    }

    pub fn send_monitor(&self, cmd: crate::monitor::MonitorCmd) -> bool {
        lock(&self.monitor_tx).as_ref().map(|tx| tx.send(cmd).is_ok()).unwrap_or(false)
    }

    // ------------------------------------------------------------ state

    pub fn set_plex_state(&self, state: PlexState) {
        let changed = {
            let mut s = lock(&self.shared);
            let changed = s.plex != state;
            s.plex = state;
            changed
        };
        if changed {
            log::debug!("Plex state: {:?}", state);
        }
    }

    pub fn plex_state(&self) -> PlexState {
        lock(&self.shared).plex
    }

    pub fn update_shared(&self, f: impl FnOnce(&mut Shared)) {
        f(&mut lock(&self.shared));
    }

    // ------------------------------------------------------------ events for the tray

    /// A notification: shown by the tray app on this PC and/or sent to Home Assistant, as the
    /// Notifications page says for this kind.
    pub fn push_event(&self, kind: EventKind, title: &str, body: &str) {
        let (pc, ha) = self.settings().notifications.route(kind);
        {
            let mut ev = lock(&self.events);
            ev.0 += 1;
            let seq = ev.0;
            ev.1.push(TrayEvent { seq, kind, title: title.to_string(), body: body.to_string(), pc });
            if ev.1.len() > 50 {
                let excess = ev.1.len() - 50;
                ev.1.drain(..excess);
            }
        }
        if ha {
            self.send_notify(crate::notify::NotifyMsg::Event {
                kind,
                title: title.to_string(),
                body: body.to_string(),
            });
        }
    }

    pub fn status(&self, since: u64, can_manage: bool) -> StatusInfo {
        let s = lock(&self.shared).clone();
        let (last_seq, events) = {
            let ev = lock(&self.events);
            // A tray that has just started asks with since = u64::MAX: it only wants the counter.
            let events = if since == u64::MAX {
                Vec::new()
            } else {
                ev.1.iter().filter(|e| e.seq > since).cloned().collect()
            };
            (ev.0, events)
        };
        let last_down = lock(&self.plex_outages).last().cloned();
        let maintenance_time = self.settings().optimise.schedule_time;
        StatusInfo {
            service_version: VERSION.to_string(),
            plex: s.plex,
            plex_installed: s.plex_installed,
            running_since: s.running_since,
            plex_version: s.plex_version,
            can_manage,
            remote: s.remote,
            aux: s.aux,
            events,
            last_seq,
            watching: s.watching,
            task: s.task,
            last_down,
            sessions: s.sessions,
            note: s.note,
            plex_update: s.plex_update,
            plex_update_checked: s.plex_update_checked,
            plex_update_note: s.plex_update_note,
            maintenance_time,
            app_updating: s.app_updating,
            mqtt_status: s.mqtt_status,
            mqtt_ok: s.mqtt_ok,
        }
    }

    // ------------------------------------------------------------ Plex outages

    /// Plex has gone down. Logged every time, whatever the reason; recorded once per outage.
    pub fn plex_down(&self, reason: &str, detail: &str, intentional: bool) {
        let detail_text = if detail.is_empty() { String::new() } else { format!(" ({detail})") };
        if intentional {
            log::info!("Plex is down: {reason}{detail_text}.");
        } else {
            log::warn!("Plex is down: {reason}{detail_text}.");
        }
        let new_unexpected = {
            let mut list = lock(&self.plex_outages);
            let already_open = list.last().map(|o| o.end.is_none()).unwrap_or(false);
            if already_open {
                // Already down (e.g. crashed, then failed to restart): add to the detail.
                if let Some(open) = list.last_mut() {
                    if !open.detail.contains(reason) && open.reason != reason {
                        if !open.detail.is_empty() {
                            open.detail.push_str("; ");
                        }
                        open.detail.push_str(&format!("then {reason}{detail_text}"));
                    }
                }
                false
            } else {
                list.push(PlexOutage {
                    start: Utc::now(),
                    end: None,
                    reason: reason.to_string(),
                    detail: detail.to_string(),
                    intentional,
                });
                !intentional
            }
        };
        if new_unexpected {
            self.push_event(EventKind::Plex, "Plex has stopped", &format!("{reason}{detail_text}"));
        }
        self.save_plex_outages();
    }

    /// Plex is running again: close the open outage, if any.
    pub fn plex_up(&self) {
        let closed = {
            let mut list = lock(&self.plex_outages);
            match list.last_mut() {
                Some(open) if open.end.is_none() => {
                    let now = Utc::now();
                    open.end = Some(now);
                    let took = format_duration((now - open.start).num_seconds());
                    log::info!("Plex is back up after {took} (was down: {}).", open.reason);
                    Some((took, open.reason.clone(), !open.intentional))
                }
                _ => None,
            }
        };
        if let Some((took, reason, unexpected)) = closed {
            if unexpected {
                self.push_event(EventKind::Plex, "Plex is running again", &format!("Back after {took} ({reason})"));
            }
            self.save_plex_outages();
        }
    }

    pub fn plex_outages(&self, days: u32) -> Vec<PlexOutage> {
        let from = Utc::now() - chrono::Duration::days(days.clamp(1, PLEX_HISTORY_DAYS as u32) as i64);
        lock(&self.plex_outages)
            .iter()
            .filter(|o| o.end.unwrap_or_else(Utc::now) >= from)
            .cloned()
            .collect()
    }

    fn save_plex_outages(&self) {
        let mut list = lock(&self.plex_outages);
        let cutoff = Utc::now() - chrono::Duration::days(PLEX_HISTORY_DAYS);
        list.retain(|o| o.end.map(|e| e >= cutoff).unwrap_or(true));
        if let Err(e) = write_json(&self.data_dir.join(PLEX_HISTORY_FILE), &*list) {
            log::warn!("Couldn't save Plex outage history: {e}");
        }
    }

    pub fn library_folders(&self) -> Vec<String> {
        lock(&self.library_folders).clone()
    }

    pub fn set_library_folders(&self, folders: Vec<String>) {
        let mut current = lock(&self.library_folders);
        if *current != folders {
            *current = folders;
            if let Err(e) = write_json(&self.data_dir.join(LIBRARY_FOLDERS_FILE), &*current) {
                log::warn!("Couldn't save the library folder list: {e}");
            }
        }
    }

    /// Log when Plex's version changes (it was updated).
    pub fn note_plex_version(&self, version: &str) {
        if version.is_empty() {
            return;
        }
        let path = self.data_dir.join(PLEX_VERSION_FILE);
        let before = std::fs::read_to_string(&path).unwrap_or_default().trim().to_string();
        if before != version {
            if !before.is_empty() {
                log::info!("Plex Media Server was updated from {before} to {version}.");
                self.push_event(EventKind::Update, "Plex was updated", &format!("{before} → {version}"));
            }
            let _ = std::fs::write(&path, version);
        }
        self.update_shared(|s| {
            if s.plex_update.as_deref() == Some(version) {
                s.plex_update = None;
            }
        });
    }

    /// Forget drops that have ended (an ongoing one is kept).
    pub fn clear_remote_outages(&self) {
        lock(&self.remote_outages).retain(|o| o.end.is_none());
        log::info!("Remote access history cleared from the tray.");
        self.save_remote_outages();
    }

    pub fn save_remote_outages(&self) {
        let days = self.settings().remote_history_days.clamp(7, 365) as i64;
        let mut list = lock(&self.remote_outages);
        let cutoff = Utc::now() - chrono::Duration::days(days);
        list.retain(|o| o.end.map(|e| e >= cutoff).unwrap_or(true));
        if let Err(e) = write_json(&self.data_dir.join(REMOTE_HISTORY_FILE), &*list) {
            log::warn!("Couldn't save remote access history: {e}");
        }
    }
}

// ---------------------------------------------------------------- files

fn load_settings(dir: &Path) -> Settings {
    let path = dir.join(SETTINGS_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => match Settings::from_json(&text) {
            Ok(s) => s,
            Err(e) => {
                // Leave the broken file alone so it can be fixed, but keep running.
                log::error!("Couldn't read Settings.json, using default settings: {e}");
                Settings::default()
            }
        },
        Err(_) => {
            let s = Settings::default();
            let _ = write_json_text(&path, &s.to_json());
            s
        }
    }
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("Couldn't read {}: {e}", path.display());
            None
        }
    }
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(std::io::Error::other)?;
    write_json_text(path, &text)
}

/// Write to a temporary file and swap it in, so a crash part way can't leave a half-written file.
pub fn write_json_text(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}
