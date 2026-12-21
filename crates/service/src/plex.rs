//! Starting, watching and stopping Plex Media Server.
//!
//! One thread owns the Plex process and handles every start/stop request in turn, so a
//! tray click, the health check, an update finishing and the auto-restart timer can never
//! trip over each other.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use pms_common::win::{self, Hive};
use pms_common::{PlexState, Settings, PLEX_REG_KEY};

use crate::aux_apps::AuxManager;
use crate::state::Core;

/// How long Plex gets to close by itself before it is ended.
const GRACEFUL_CLOSE: Duration = Duration::from_secs(20);
/// How long to look for an updater after Plex exits by itself.
const UPDATER_GRACE: Duration = Duration::from_secs(10);
/// Give up waiting for an update after this long and start Plex anyway.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

const PLEX_EXE: &str = "Plex Media Server.exe";

/// Programs Plex starts that must not be left running when it stops.
const HELPERS: &[&str] = &[
    "Plex DLNA Server",
    "PlexScriptHost",
    "PlexTranscoder",
    "Plex Transcoder",
    "PlexNewTranscoder",
    "Plex Media Scanner",
    "PlexRelay",
    "Plex Relay",
    "EasyAudioEncoder",
    "Plex Tuner Service",
    "Plex Media Fingerprinter",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Stop pressed in the tray.
    User,
    /// Restart pressed in the tray.
    UserRestart,
    /// Health check: Plex stopped answering.
    NotResponding,
    /// Watchdog: Plex answered very slowly for several minutes.
    WatchdogSlow,
    /// Watchdog: the transcoder used lots of CPU with nobody watching.
    WatchdogTranscoder,
    /// Optimise: deep clean.
    DeepClean,
    /// Optimise: restoring a database backup.
    Restore,
    /// The service is stopping (or Windows is shutting down).
    ServiceStopping,
}

impl StopReason {
    fn describe(self) -> &'static str {
        match self {
            StopReason::User => "Stopped from the tray",
            StopReason::UserRestart => "Restarted from the tray",
            StopReason::NotResponding => "Not responding",
            StopReason::WatchdogSlow => "Restarted by the watchdog: answering very slowly",
            StopReason::WatchdogTranscoder => "Restarted by the watchdog: transcoder stuck with nobody watching",
            StopReason::DeepClean => "Stopped for a deep clean",
            StopReason::Restore => "Stopped to restore a database backup",
            StopReason::ServiceStopping => "Service stopped or Windows shutting down",
        }
    }

    fn intentional(self) -> bool {
        !matches!(self, StopReason::NotResponding | StopReason::WatchdogSlow | StopReason::WatchdogTranscoder)
    }
}

pub enum PlexCmd {
    Start,
    /// Stop, then reply on `done` (if given) once Plex has gone.
    Stop { reason: StopReason, done: Option<Sender<()>> },
    Restart { reason: StopReason },
    StartAux(String),
    StopAux(String),
    SettingsChanged,
    /// Stop everything and end the thread.
    Shutdown { done: Sender<()> },
}

// ---------------------------------------------------------------- Plex locations

/// Plex's data folder ("…\Plex Media Server"), honouring a custom location set in Plex.
pub fn data_dir() -> PathBuf {
    let base = win::reg_get_string(Hive::CurrentUser, PLEX_REG_KEY, "LocalAppDataPath")
        .map(PathBuf::from)
        .unwrap_or_else(win::local_app_data);
    base.join("Plex Media Server")
}

/// The Plex sign-in token, if Plex is signed in.
pub fn token() -> Option<String> {
    win::reg_get_string(Hive::CurrentUser, PLEX_REG_KEY, "PlexOnlineToken")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn as_exe(p: &Path) -> Option<PathBuf> {
    if p.is_file() {
        Some(p.to_path_buf())
    } else if p.is_dir() && p.join(PLEX_EXE).is_file() {
        Some(p.join(PLEX_EXE))
    } else {
        None
    }
}

/// Find "Plex Media Server.exe".
pub fn find_plex_exe(settings: &Settings, service_dir: &Path) -> Option<PathBuf> {
    // 1. Chosen in the service settings.
    let user = settings.user_defined_install_location.trim();
    if !user.is_empty() {
        if let Some(p) = as_exe(Path::new(user)) {
            return Some(p);
        }
        log::warn!("The Plex location in the settings ({user}) wasn't found, looking elsewhere.");
    }
    // 2. location.txt in the service folder (kept from 1.x).
    if let Ok(text) = std::fs::read_to_string(service_dir.join("location.txt")) {
        if let Some(p) = text.lines().next().and_then(|l| as_exe(Path::new(l.trim()))) {
            return Some(p);
        }
    }
    // 3. Where Plex says it is installed. (1.x checked this as if it were the exe, so it never matched.)
    for hive in [Hive::CurrentUser, Hive::LocalMachine] {
        if let Some(folder) = win::reg_get_string(hive, PLEX_REG_KEY, "InstallFolder") {
            if let Some(p) = as_exe(Path::new(folder.trim())) {
                return Some(p);
            }
        }
    }
    // 4. The usual places.
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\Plex\Plex Media Server"),
        PathBuf::from(r"C:\Program Files (x86)\Plex\Plex Media Server"),
    ];
    for var in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(var) {
            candidates.push(PathBuf::from(pf).join(r"Plex\Plex Media Server"));
        }
    }
    candidates.iter().find_map(|c| as_exe(c))
}

/// Plex's own SQLite tool, next to Plex.
pub fn plex_sqlite(plex_exe: &Path) -> Option<PathBuf> {
    let p = plex_exe.parent()?.join("Plex SQLite.exe");
    p.is_file().then_some(p)
}

fn purge_autostart() {
    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    if win::reg_get_string(Hive::CurrentUser, RUN, "Plex Media Server").is_some() {
        if win::reg_delete_value(Hive::CurrentUser, RUN, "Plex Media Server") {
            log::info!("Removed Plex's own start-at-sign-in entry (the service starts it instead).");
        } else {
            log::warn!("Couldn't remove Plex's start-at-sign-in entry.");
        }
    }
}

/// Stop Plex opening a browser on first run.
fn disable_first_run() {
    if win::reg_get_dword(Hive::CurrentUser, PLEX_REG_KEY, "FirstRun") != Some(0)
        && !win::reg_set_dword(Hive::CurrentUser, PLEX_REG_KEY, "FirstRun", 0)
    {
        log::warn!("Couldn't set Plex's FirstRun value to 0.");
    }
}

fn kill_helpers() {
    for name in HELPERS {
        for pid in win::find_processes(name) {
            log::info!("Stopping {name} (process {pid}).");
            if !win::terminate(pid) {
                log::warn!("Couldn't stop {name} (process {pid}).");
            }
        }
    }
}

/// A Plex update is being installed right now.
fn updater_running() -> Option<String> {
    win::list_processes().into_iter().map(|p| p.name).find(|name| {
        let n = name.to_ascii_lowercase();
        // The launcher, and the Plex installer itself (PlexMediaServer-1.41.x.y-…-x86_64.exe).
        // The always-running "Plex Update Service" isn't counted: 1.x waited on it, so a crash
        // could be mistaken for an update and Plex was never restarted.
        n.starts_with("plex update service launcher") || n.starts_with("plexmediaserver-")
    })
}

fn describe_exit(code: Option<i32>) -> String {
    match code {
        None => "no exit code".into(),
        Some(c) if (c as u32) > 0xFFFF => format!("exit code 0x{:08X}", c as u32),
        Some(c) => format!("exit code {c}"),
    }
}

// ---------------------------------------------------------------- supervisor

pub struct Supervisor {
    core: Arc<Core>,
    child: Option<Child>,
    aux: AuxManager,
    restart_at: Option<Instant>,
    updating_since: Option<Instant>,
    updater_gone_since: Option<Instant>,
    /// Logged "not installed" already.
    missing_logged: bool,
    rx: Receiver<PlexCmd>,
    /// Requests that arrived while waiting for library folders, handled next.
    pending: std::collections::VecDeque<PlexCmd>,
}

impl Supervisor {
    pub fn spawn(core: Arc<Core>, rx: Receiver<PlexCmd>) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("plex".into())
            .spawn(move || {
                let mut s = Supervisor {
                    core,
                    child: None,
                    aux: AuxManager::default(),
                    restart_at: None,
                    updating_since: None,
                    updater_gone_since: None,
                    missing_logged: false,
                    rx,
                    pending: std::collections::VecDeque::new(),
                };
                s.run();
            })
            .expect("couldn't start the Plex thread")
    }

    fn next_command(&mut self) -> Result<PlexCmd, RecvTimeoutError> {
        match self.pending.pop_front() {
            Some(cmd) => Ok(cmd),
            None => self.rx.recv_timeout(Duration::from_secs(1)),
        }
    }

    fn run(&mut self) {
        loop {
            match self.next_command() {
                Ok(PlexCmd::Start) => {
                    self.restart_at = None;
                    self.updating_since = None;
                    self.start();
                }
                Ok(PlexCmd::Stop { reason, done }) => {
                    self.restart_at = None;
                    self.updating_since = None;
                    self.stop(reason);
                    if let Some(d) = done {
                        let _ = d.send(());
                    }
                }
                Ok(PlexCmd::Restart { reason }) => {
                    self.updating_since = None;
                    log::info!("Restarting Plex ({}).", reason.describe().to_lowercase());
                    self.stop(reason);
                    let delay = self.core.settings().restart_delay.max(0) as u64;
                    self.core.set_plex_state(PlexState::Starting);
                    self.restart_at = Some(Instant::now() + Duration::from_secs(delay.max(2)));
                }
                Ok(PlexCmd::StartAux(name)) => self.aux.start_one(&name),
                Ok(PlexCmd::StopAux(name)) => self.aux.stop_one(&name),
                Ok(PlexCmd::SettingsChanged) => {
                    let running = self.plex_alive();
                    self.aux.sync(&self.core.settings().auxiliary_applications, running);
                }
                Ok(PlexCmd::Shutdown { done }) => {
                    self.restart_at = None;
                    self.updating_since = None;
                    self.stop(StopReason::ServiceStopping);
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop(StopReason::ServiceStopping);
                    return;
                }
            }
            self.poll();
        }
    }

    fn plex_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(c) => matches!(c.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn publish_aux(&mut self) {
        let statuses = self.aux.statuses(&self.core.settings().auxiliary_applications);
        self.core.update_shared(|s| s.aux = statuses);
    }

    fn poll(&mut self) {
        self.aux.poll();
        self.publish_aux();

        // Waiting to restart.
        if let Some(at) = self.restart_at {
            if Instant::now() >= at {
                self.restart_at = None;
                self.start();
            }
        }

        // Waiting for an update to finish.
        if let Some(since) = self.updating_since {
            if updater_running().is_some() {
                self.updater_gone_since = None;
                if since.elapsed() > UPDATE_TIMEOUT {
                    log::warn!("The Plex update has taken over 20 minutes, starting Plex anyway.");
                    self.updating_since = None;
                    self.start();
                }
            } else {
                let gone = *self.updater_gone_since.get_or_insert_with(Instant::now);
                if gone.elapsed() >= Duration::from_secs(5) {
                    log::info!("Plex update finished, starting Plex.");
                    self.updating_since = None;
                    self.updater_gone_since = None;
                    self.start();
                }
            }
        }

        // Plex exited by itself?
        let exited = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => Some(status.code()),
                Ok(None) => None,
                Err(_) => Some(None),
            },
            None => None,
        };
        if let Some(code) = exited {
            self.child = None;
            self.on_plex_exited(code);
        }
    }

    fn on_plex_exited(&mut self, code: Option<i32>) {
        self.core.update_shared(|s| s.running_since = None);

        // An update closes Plex and then runs the installer: look for it for a few seconds.
        let look_until = Instant::now() + UPDATER_GRACE;
        let mut updater = updater_running();
        while updater.is_none() && Instant::now() < look_until {
            std::thread::sleep(Duration::from_millis(500));
            updater = updater_running();
        }
        if let Some(name) = updater {
            self.core.set_plex_state(PlexState::Updating);
            self.core.plex_down("Updating", &format!("{name} is installing a new version"), true);
            self.updating_since = Some(Instant::now());
            self.updater_gone_since = None;
            self.aux.stop_all();
            return;
        }

        kill_helpers();
        self.aux.stop_all();
        let reason = if code == Some(0) { "Stopped by itself" } else { "Crashed" };
        self.core.plex_down(reason, &describe_exit(code), false);

        let settings = self.core.settings();
        if settings.auto_restart {
            let delay = settings.restart_delay.max(0) as u64;
            log::info!("Restarting Plex in {delay} seconds.");
            self.core.set_plex_state(PlexState::Starting);
            self.restart_at = Some(Instant::now() + Duration::from_secs(delay));
        } else {
            log::info!("Plex won't be restarted: 'Restart Plex if it stops' is off.");
            self.core.set_plex_state(PlexState::Stopped);
        }
    }

    fn start(&mut self) {
        let settings = self.core.settings();
        let Some(exe) = find_plex_exe(&settings, &self.core.data_dir) else {
            if !self.missing_logged {
                self.core.plex_down("Not installed", "Plex Media Server.exe wasn't found", false);
                self.missing_logged = true;
            }
            self.core.update_shared(|s| {
                s.plex_installed = false;
                s.plex_exe = None;
            });
            self.core.set_plex_state(PlexState::Stopped);
            return;
        };
        self.missing_logged = false;
        let version = win::file_version(&exe).unwrap_or_default();
        self.core.update_shared(|s| {
            s.plex_installed = true;
            s.plex_exe = Some(exe.clone());
            s.plex_version = version.clone();
        });

        if self.plex_alive() {
            log::info!("Plex is already running.");
            self.core.set_plex_state(PlexState::Running);
            return;
        }

        self.core.set_plex_state(PlexState::Starting);
        log::info!("Plex Media Server {version} found at {}.", exe.display());

        self.core.note_plex_version(&version);
        let failed = crate::drives::map_all(&settings);
        if !failed.is_empty() && !settings.start_plex_on_mount_fail {
            self.core.plex_down(
                "Drive mapping failed",
                &format!("{} (Plex isn't started when a drive can't be mapped)", failed.join(", ")),
                false,
            );
            self.core.set_plex_state(PlexState::Stopped);
            return;
        }

        if settings.wait_for_libraries && !self.wait_for_library_folders(&settings) {
            // Stop (or the service stopping) was asked for while waiting.
            self.core.update_shared(|s| s.note = None);
            self.core.set_plex_state(PlexState::Stopped);
            return;
        }
        self.core.update_shared(|s| s.note = None);

        purge_autostart();
        disable_first_run();

        // Plex only allows one copy: close any that's already running (e.g. started by an updater).
        let existing = win::find_processes(PLEX_EXE);
        if !existing.is_empty() {
            log::info!("Closing a copy of Plex that was already running.");
            for pid in existing {
                if !win::close_or_kill(pid, GRACEFUL_CLOSE) {
                    log::warn!("Plex process {pid} didn't close.");
                }
            }
            kill_helpers();
        }

        let mut cmd = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        cmd.arg("-noninteractive");
        match cmd.spawn() {
            Ok(child) => {
                log::info!("Plex Media Server started (process {}).", child.id());
                self.child = Some(child);
                self.core.update_shared(|s| s.running_since = Some(Utc::now()));
                self.core.set_plex_state(PlexState::Running);
                self.core.plex_up();
                self.aux.start_all(&settings.auxiliary_applications);
                self.publish_aux();
            }
            Err(e) => {
                self.core.plex_down("Failed to start", &e.to_string(), false);
                self.core.set_plex_state(PlexState::Stopped);
            }
        }
    }

    /// Wait until every library folder Plex used last time can be reached (a NAS may still be
    /// waking up). Starting Plex before then makes it mark those libraries unavailable.
    /// Returns false if Stop was asked for while waiting.
    fn wait_for_library_folders(&mut self, settings: &Settings) -> bool {
        let folders = self.core.library_folders();
        if folders.is_empty() {
            return true;
        }
        let limit = Duration::from_secs(settings.wait_for_libraries_minutes.max(1) as u64 * 60);
        let start = Instant::now();
        let mut logged = false;
        loop {
            let missing: Vec<&String> = folders.iter().filter(|f| !Path::new(f.as_str()).exists()).collect();
            if missing.is_empty() {
                if logged {
                    log::info!("All library folders can be reached after {} seconds.", start.elapsed().as_secs());
                }
                return true;
            }
            if start.elapsed() >= limit {
                let list = missing.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ");
                log::warn!(
                    "Starting Plex anyway: after {} minutes these library folders still can't be reached: {list}",
                    limit.as_secs() / 60,
                );
                self.core.push_event(
                    pms_common::EventKind::Folders,
                    "Library folders still offline",
                    &format!("Plex started anyway after {} minutes. Missing: {list}", limit.as_secs() / 60),
                );
                return true;
            }
            if !logged {
                let list = missing.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ");
                log::info!("Waiting for library folders before starting Plex: {list}");
                self.core.push_event(
                    pms_common::EventKind::Folders,
                    "Library folders offline",
                    &format!("Plex is waiting for {list} before it starts."),
                );
                logged = true;
            }
            let note = format!("waiting for {}", missing[0]);
            self.core.update_shared(|s| s.note = Some(note));
            match self.rx.recv_timeout(Duration::from_secs(5)) {
                Ok(cmd @ (PlexCmd::Stop { .. } | PlexCmd::Shutdown { .. } | PlexCmd::Restart { .. })) => {
                    log::info!("Stopped waiting for library folders.");
                    self.pending.push_front(cmd);
                    return false;
                }
                Ok(PlexCmd::Start) => {} // already starting
                Ok(other) => self.pending.push_back(other),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn stop(&mut self, reason: StopReason) {
        let was_running = self.plex_alive();
        let was_updating = self.core.plex_state() == PlexState::Updating;
        if was_running || was_updating {
            self.core.set_plex_state(PlexState::Stopping);
            self.core.plex_down(reason.describe(), "", reason.intentional());
        }

        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            // Ask Plex to close so it can finish writing its database; ending it straight away risks
            // leaving it half-written.
            log::info!("Asking Plex to close.");
            let mut closed = false;
            if win::post_close_to_windows(pid) > 0 {
                let until = Instant::now() + GRACEFUL_CLOSE;
                while Instant::now() < until {
                    if !matches!(child.try_wait(), Ok(None)) {
                        closed = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
            if closed {
                log::info!("Plex closed.");
            } else {
                log::warn!("Plex didn't close within {} seconds, ending it.", GRACEFUL_CLOSE.as_secs());
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        kill_helpers();
        self.aux.stop_all();
        self.publish_aux();
        self.core.update_shared(|s| s.running_since = None);
        self.core.set_plex_state(PlexState::Stopped);
    }
}
