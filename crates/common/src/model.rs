//! Status types shared by the service, the tray app and Setup.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlexState {
    Running,
    Updating,
    #[default]
    Stopped,
    Starting,
    Stopping,
}

impl PlexState {
    pub fn describe(self) -> &'static str {
        match self {
            PlexState::Running => "Running",
            PlexState::Updating => "Updating…",
            PlexState::Stopped => "Stopped",
            PlexState::Starting => "Starting…",
            PlexState::Stopping => "Stopping…",
        }
    }
}

/// Remote access as last seen by the service.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RemoteState {
    /// Not checked yet, or Plex didn't answer the check.
    #[default]
    Unknown,
    Reachable,
    NotReachable,
    /// Plex is still setting up remote access (normal for a few minutes).
    Waiting,
    /// Turned off in Plex's settings by the user.
    Off,
    NotSignedIn,
    PlexNotRunning,
    NotMonitoring,
    /// Not reachable, and plex.tv can't be reached either: the internet connection is down.
    InternetDown,
}

impl RemoteState {
    pub fn describe(self) -> &'static str {
        match self {
            RemoteState::Unknown => "Checking…",
            RemoteState::Reachable => "Reachable",
            RemoteState::NotReachable => "Not reachable",
            RemoteState::Waiting => "Setting up…",
            RemoteState::Off => "Turned off in Plex",
            RemoteState::NotSignedIn => "Plex isn't signed in",
            RemoteState::PlexNotRunning => "Plex isn't running",
            RemoteState::NotMonitoring => "Not monitored",
            RemoteState::InternetDown => "Internet is down",
        }
    }

    /// Counts as a drop on the graph.
    pub fn is_down(self) -> bool {
        matches!(self, RemoteState::NotReachable | RemoteState::InternetDown)
    }
}

/// How a remote access drop ended. Read from 1.x files as a number, written as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Resolution {
    #[default]
    Ongoing,
    CameBackByItself,
    FixedByRetry,
    FixedByRemoteAccessRestart,
    PlexStopped,
    /// New in 2.0: you turned remote access off in Plex during the drop.
    TurnedOff,
}

impl Resolution {
    const NAMES: [&'static str; 6] = [
        "Ongoing",
        "CameBackByItself",
        "FixedByRetry",
        "FixedByRemoteAccessRestart",
        "PlexStopped",
        "TurnedOff",
    ];
    const ALL: [Resolution; 6] = [
        Resolution::Ongoing,
        Resolution::CameBackByItself,
        Resolution::FixedByRetry,
        Resolution::FixedByRemoteAccessRestart,
        Resolution::PlexStopped,
        Resolution::TurnedOff,
    ];

    pub fn describe(self) -> &'static str {
        match self {
            Resolution::Ongoing => "still down",
            Resolution::CameBackByItself => "came back by itself",
            Resolution::FixedByRetry => "fixed by retrying",
            Resolution::FixedByRemoteAccessRestart => "fixed by turning remote access off and on",
            Resolution::PlexStopped => "ended when Plex stopped",
            Resolution::TurnedOff => "remote access was turned off",
        }
    }
}

impl Serialize for Resolution {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(Self::NAMES[*self as usize])
    }
}

impl<'de> Deserialize<'de> for Resolution {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        let found = match &v {
            serde_json::Value::Number(n) => n.as_u64().and_then(|i| Self::ALL.get(i as usize).copied()),
            serde_json::Value::String(s) => Self::NAMES
                .iter()
                .position(|n| n.eq_ignore_ascii_case(s))
                .map(|i| Self::ALL[i]),
            _ => None,
        };
        Ok(found.unwrap_or_default())
    }
}

/// One period when remote access was down. Same field names as 1.x's RemoteAccessHistory.json.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct RemoteOutage {
    pub start: DateTime<Utc>,
    #[serde(default)]
    pub end: Option<DateTime<Utc>>,
    #[serde(default)]
    pub resolution: Resolution,
    /// New in 2.0: Plex's reason, or "Internet down".
    #[serde(default)]
    pub cause: String,
    /// The public IP address before the drop and after it ended (a change usually means the
    /// internet provider gave the router a new address).
    #[serde(default)]
    pub public_ip_before: String,
    #[serde(default)]
    pub public_ip_after: String,
    /// The internet connection itself was down at some point during the drop.
    #[serde(default)]
    pub internet_down: bool,
    /// What was tried to fix it.
    #[serde(default)]
    pub fixes: Vec<FixAttempt>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct FixAttempt {
    pub at: DateTime<Utc>,
    /// e.g. "Asked Plex to test its connection again"
    pub action: String,
    /// e.g. "accepted", "failed: HTTP 500"
    pub result: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct RemoteStatus {
    pub state: RemoteState,
    /// "203.0.113.5:32400"
    pub public_address: String,
    /// Plex's own explanation when it isn't working.
    pub message: String,
    pub since: Option<DateTime<Utc>>,
    pub last_checked: Option<DateTime<Utc>>,
    /// A check or fix asked for from the tray is running.
    pub busy: bool,
    pub retried_at: Option<DateTime<Utc>>,
    pub restarted_at: Option<DateTime<Utc>>,
    /// e.g. "Turn remote access off and on"
    pub next_action: String,
    pub next_action_at: Option<DateTime<Utc>>,
    /// When the tray's Retry button can be used again.
    pub retry_available_at: Option<DateTime<Utc>>,
    /// How Plex sets up the router: "Automatic (UPnP / NAT-PMP)" or "Manual: port 32400".
    #[serde(default)]
    pub port_mapping: String,
    #[serde(default)]
    pub manual_port: bool,
}

/// One period when Plex itself was down, for any reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PlexOutage {
    pub start: DateTime<Utc>,
    #[serde(default)]
    pub end: Option<DateTime<Utc>>,
    /// Short reason, e.g. "Crashed", "Not responding", "Updating", "Stopped from the tray".
    pub reason: String,
    /// Extra detail, e.g. "exit code 0xC0000005".
    #[serde(default)]
    pub detail: String,
    /// Stopped on purpose (by you, an update, a deep clean or Windows shutting down).
    #[serde(default)]
    pub intentional: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AuxStatus {
    pub name: String,
    pub running: bool,
    pub url: String,
}

/// Something playing right now.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SessionInfo {
    pub user: String,
    /// "Show – Episode" or the film's title.
    pub title: String,
    /// The device, e.g. "SHIELD Android TV".
    pub player: String,
    pub transcoding: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// Plex stopped or restarted (by itself, by the watchdog, or for an update).
    Plex,
    RemoteAccess,
    Optimise,
    /// The weekly remote access summary.
    Weekly,
    /// Library folders offline at start-up.
    Folders,
    /// Plex or this app: an update is available or was installed.
    Update,
    /// "Send test" on the Notifications page.
    Test,
}

impl EventKind {
    /// The name Home Assistant sees as the event type.
    pub fn key(self) -> &'static str {
        match self {
            EventKind::Plex => "plex",
            EventKind::RemoteAccess => "remote_access",
            EventKind::Optimise => "optimise",
            EventKind::Weekly => "weekly_summary",
            EventKind::Folders => "library_folders",
            EventKind::Update => "update",
            EventKind::Test => "test",
        }
    }

    pub const ALL: [EventKind; 7] = [
        EventKind::Plex,
        EventKind::RemoteAccess,
        EventKind::Optimise,
        EventKind::Weekly,
        EventKind::Folders,
        EventKind::Update,
        EventKind::Test,
    ];
}

fn yes() -> bool {
    true
}

/// Something the tray may show as a notification.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TrayEvent {
    pub seq: u64,
    pub kind: EventKind,
    pub title: String,
    pub body: String,
    /// Show it on this PC (the Notifications page can send some kinds to Home Assistant only).
    #[serde(default = "yes")]
    pub pc: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct StatusInfo {
    pub service_version: String,
    pub plex: PlexState,
    pub plex_installed: bool,
    pub running_since: Option<DateTime<Utc>>,
    pub plex_version: String,
    /// The caller may control the service (administrator, the service account or
    /// a member of "Plex Service Administrators").
    pub can_manage: bool,
    pub remote: RemoteStatus,
    pub aux: Vec<AuxStatus>,
    /// Events after the `since` the caller asked for.
    pub events: Vec<TrayEvent>,
    pub last_seq: u64,
    /// People playing something right now (None = unknown).
    pub watching: Option<u32>,
    /// Optimise task running right now, e.g. "Deep clean: compacting the database".
    pub task: Option<String>,
    /// The most recent time Plex was down.
    pub last_down: Option<PlexOutage>,
    /// What's playing (when Plex could tell us).
    #[serde(default)]
    pub sessions: Vec<SessionInfo>,
    /// Extra detail while starting, e.g. "waiting for \\nas\media".
    #[serde(default)]
    pub note: Option<String>,
    /// A newer Plex Media Server version that can be installed.
    #[serde(default)]
    pub plex_update: Option<String>,
    /// When the service last looked for a Plex update.
    #[serde(default)]
    pub plex_update_checked: Option<DateTime<Utc>>,
    /// Result of that check, e.g. "Up to date" or why it couldn't check.
    #[serde(default)]
    pub plex_update_note: String,
    /// The maintenance time ("04:00"), from the Optimise schedule.
    #[serde(default)]
    pub maintenance_time: String,
    /// The service is installing a new version of itself: the tray app reopens afterwards.
    #[serde(default)]
    pub app_updating: bool,
    /// Home Assistant (MQTT): "" when off, else what happened last, e.g. "Connected · sent 10:42".
    #[serde(default)]
    pub mqtt_status: String,
    /// The last MQTT connection worked (None when off or not tried yet).
    #[serde(default)]
    pub mqtt_ok: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptimiseTask {
    Quick,
    DeepClean,
    EmptyTrash,
    CleanBundles,
    ClearPhotoCache,
    ClearTranscodeTemp,
}

impl OptimiseTask {
    pub fn describe(self) -> &'static str {
        match self {
            OptimiseTask::Quick => "Quick optimise",
            OptimiseTask::DeepClean => "Deep clean",
            OptimiseTask::EmptyTrash => "Empty library trash",
            OptimiseTask::CleanBundles => "Clean old bundles",
            OptimiseTask::ClearPhotoCache => "Clear photo and artwork cache",
            OptimiseTask::ClearTranscodeTemp => "Clear leftover transcoder files",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OptimiseRun {
    pub started: DateTime<Utc>,
    pub finished: DateTime<Utc>,
    /// "Scheduled" or "Manual"
    pub trigger: String,
    /// e.g. "Deep clean · database 3.1 GB → 2.4 GB"
    pub summary: String,
    pub freed_bytes: u64,
    #[serde(default)]
    pub deep_clean: bool,
    #[serde(default)]
    pub plex_stopped_secs: Option<u64>,
    pub ok: bool,
    /// Deep clean: library database size afterwards (for the Database health chart).
    #[serde(default)]
    pub db_size_after: Option<u64>,
    /// Deep clean: the integrity check passed.
    #[serde(default)]
    pub integrity_ok: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct BackupInfo {
    /// Folder name, e.g. "2026-11-09_0400"
    pub name: String,
    pub created: Option<DateTime<Utc>>,
    pub size: u64,
    /// Why it was taken, e.g. "before deep clean".
    #[serde(default)]
    pub reason: String,
    /// Plex Media Server version when it was taken ("" for backups made before 2.0.2).
    #[serde(default)]
    pub plex_version: String,
    #[serde(default)]
    pub db_size: u64,
    #[serde(default)]
    pub blobs_size: u64,
    /// Has Plex's Preferences.xml and registry settings too.
    #[serde(default)]
    pub includes_settings: bool,
    /// The database passed its integrity check when it was backed up.
    #[serde(default)]
    pub integrity_ok: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct OptimiseInfo {
    pub db_size: u64,
    pub blobs_size: u64,
    /// Unused space inside the library database, 0–100. None when it couldn't be read.
    pub free_percent: Option<f32>,
    pub last_deep_clean: Option<DateTime<Utc>>,
    pub photo_cache_size: u64,
    pub transcode_size: u64,
    pub backups: Vec<BackupInfo>,
    pub history: Vec<OptimiseRun>,
    /// Plex's own SQLite tool was found (needed for deep clean).
    pub sqlite_found: bool,
    pub task: Option<String>,
    pub watching: Option<u32>,
    /// Where backups are kept right now (the chosen folder, or the default).
    #[serde(default)]
    pub backup_dir: String,
    /// The default backup folder, shown when none is chosen.
    #[serde(default)]
    pub default_backup_dir: String,
    /// Plex Media Server version running now.
    #[serde(default)]
    pub plex_version: String,
}

/// "2.4 GB"
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// "3 d 4 h", "12 min", "40 s"
pub fn format_duration(secs: i64) -> String {
    let secs = secs.max(0);
    let (d, h, m) = (secs / 86_400, (secs % 86_400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else if m > 0 {
        format!("{m} min")
    } else {
        format!("{secs} s")
    }
}
