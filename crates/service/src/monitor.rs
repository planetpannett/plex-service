//! Health check and remote access monitoring.
//!
//! Health: Plex must answer /identity. After 3 misses a minute apart it is restarted.
//!
//! Remote access (fixed in 2.0, see `classify`):
//!  - "mapped" with an error ("unreachable", "publisherror") counts as down. 1.x called it reachable.
//!  - "waiting" for more than 10 minutes counts as down. 1.x never acted on it.
//!  - If the service turned remote access off as a fix, it always turns it back on, even if the
//!    first attempt failed. 1.x then saw "off" and stopped trying.
//!  - Before fixing anything, plex.tv is checked: when the internet is down the drop is recorded
//!    as "internet down" and nothing is toggled.
//!  - Fixes back off: retry, then off/on, then wait 30 min, 1 h, 2 h, 4 h (max) before the next round,
//!    so plex.tv isn't hammered (it rate-limits with HTTP 429).
//!  - The tray's Retry button has a 2-minute cooldown.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use pms_common::{EventKind, FixAttempt, PlexState, RemoteOutage, RemoteState, Resolution, Settings};
use serde::{Deserialize, Serialize};

use crate::state::{lock, read_json, write_json, Core};
use crate::plex::{self, PlexCmd, StopReason};
use crate::plexapi::{Account, PlexApi};

const TICK: Duration = Duration::from_secs(15);
const HEALTH_EVERY: Duration = Duration::from_secs(60);
const HEALTH_MISSES: u32 = 3;
const STARTUP_GRACE: Duration = Duration::from_secs(180);
const SESSIONS_EVERY: Duration = Duration::from_secs(30);
const FOLDERS_EVERY: Duration = Duration::from_secs(10 * 60);
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const WAITING_LIMIT_MINS: i64 = 10;
const TOGGLE_AFTER_RETRY_MINS: i64 = 5;
const MANUAL_RETRY_COOLDOWN_SECS: i64 = 120;
const STATE_FILE: &str = "RemoteAccessState.json";

pub enum MonitorCmd {
    CheckNow,
    RetryNow,
    CheckPlexUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fix {
    Retry,
    Toggle,
}

/// Kept on disk so a service restart in the middle of a fix still turns remote access back on.
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Persisted {
    turned_off_by_service_at: Option<DateTime<Utc>>,
}

pub struct Monitor {
    core: Arc<Core>,
    api: PlexApi,
    health_misses: u32,
    last_health: Option<Instant>,
    last_remote: Option<Instant>,
    last_sessions: Option<Instant>,
    last_folders: Option<Instant>,
    last_update_check: Option<Instant>,
    waiting_since: Option<DateTime<Utc>>,
    next_fix: Option<(Fix, DateTime<Utc>)>,
    rounds: u32,
    persisted: Persisted,
    /// Public IP address Plex reported the last time remote access worked, and right now.
    last_good_ip: String,
    current_ip: String,
}

/// What Plex's account status means. Pure, so it can be tested.
pub fn classify(
    account: &Account,
    enabled: Option<bool>,
    waiting_since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (RemoteState, String) {
    let message = if !account.mapping_error_message.is_empty() {
        account.mapping_error_message.clone()
    } else {
        account.mapping_error.clone()
    };
    if !account.sign_in_state.is_empty() && !account.sign_in_state.eq_ignore_ascii_case("ok") {
        return (RemoteState::NotSignedIn, String::new());
    }
    if enabled == Some(false) {
        return (RemoteState::Off, String::new());
    }
    let error = account.mapping_error.trim().to_ascii_lowercase();
    let has_error = !error.is_empty() && error != "none" && error != "ok" && error != "0";
    match account.mapping_state.to_ascii_lowercase().as_str() {
        "mapped" if !has_error => (RemoteState::Reachable, String::new()),
        "mapped" => (RemoteState::NotReachable, message),
        "waiting" => {
            let stuck = waiting_since
                .map(|w| (now - w).num_minutes() >= WAITING_LIMIT_MINS)
                .unwrap_or(false);
            if stuck {
                (
                    RemoteState::NotReachable,
                    format!("Plex has been setting up remote access for over {WAITING_LIMIT_MINS} minutes"),
                )
            } else {
                (RemoteState::Waiting, message)
            }
        }
        _ => (
            RemoteState::NotReachable,
            if message.is_empty() { "Plex reports it can't be reached from outside".into() } else { message },
        ),
    }
}

fn backoff_minutes(round: u32) -> i64 {
    (30i64 << round.min(3)).min(240)
}

impl Monitor {
    pub fn spawn(core: Arc<Core>, rx: Receiver<MonitorCmd>) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("monitor".into())
            .spawn(move || {
                let persisted = read_json(&core.data_dir.join(STATE_FILE)).unwrap_or_default();
                let mut m = Monitor {
                    core,
                    api: PlexApi::new(),
                    health_misses: 0,
                    last_health: None,
                    last_remote: None,
                    last_sessions: None,
                    last_folders: None,
                    last_update_check: None,
                    waiting_since: None,
                    next_fix: None,
                    rounds: 0,
                    persisted,
                    last_good_ip: String::new(),
                    current_ip: String::new(),
                };
                m.run(rx);
            })
            .expect("couldn't start the monitor thread")
    }

    fn run(&mut self, rx: Receiver<MonitorCmd>) {
        loop {
            match rx.recv_timeout(TICK) {
                Ok(MonitorCmd::CheckNow) => self.manual(false),
                Ok(MonitorCmd::RetryNow) => self.manual(true),
                Ok(MonitorCmd::CheckPlexUpdate) => {
                    self.last_update_check = Some(Instant::now());
                    self.check_plex_update();
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    fn save_persisted(&self) {
        if let Err(e) = write_json(&self.core.data_dir.join(STATE_FILE), &self.persisted) {
            log::warn!("Couldn't save remote access state: {e}");
        }
    }

    fn plex_up(&self) -> Option<DateTime<Utc>> {
        let s = lock(&self.core.shared);
        if s.plex == PlexState::Running {
            s.running_since
        } else {
            None
        }
    }

    fn tick(&mut self) {
        let settings = self.core.settings();
        let Some(since) = self.plex_up() else {
            self.health_misses = 0;
            self.waiting_since = None;
            self.core.update_shared(|s| {
                s.watching = None;
                s.sessions.clear();
            });
            self.set_state(
                if settings.remote_access_monitor_enabled { RemoteState::PlexNotRunning } else { RemoteState::NotMonitoring },
                String::new(),
                &settings,
            );
            return;
        };
        let settled = (Utc::now() - since).to_std().map(|d| d >= STARTUP_GRACE).unwrap_or(false);

        if due(self.last_sessions, SESSIONS_EVERY) {
            self.last_sessions = Some(Instant::now());
            let sessions = plex::token().and_then(|t| self.api.sessions_detail(&t));
            self.core.update_shared(|s| {
                s.watching = sessions.as_ref().map(|l| l.len() as u32);
                s.sessions = sessions.unwrap_or_default();
            });
        }

        // Remember the library folders, so a later start can wait for them (e.g. a NAS waking up).
        if settled && due(self.last_folders, FOLDERS_EVERY) {
            self.last_folders = Some(Instant::now());
            if let Some(list) = plex::token().and_then(|t| self.api.section_locations(&t)) {
                let mut folders: Vec<String> = list.into_iter().flat_map(|(_, _, f)| f).collect();
                folders.sort();
                folders.dedup();
                self.core.set_library_folders(folders);
            }
        }

        // Look for a Plex update now and then.
        if settled && due(self.last_update_check, UPDATE_CHECK_EVERY) {
            self.last_update_check = Some(Instant::now());
            self.check_plex_update();
        }

        if settings.health_check_enabled && settled && due(self.last_health, HEALTH_EVERY) {
            self.last_health = Some(Instant::now());
            self.check_health();
        }

        if !settings.remote_access_monitor_enabled {
            self.set_state(RemoteState::NotMonitoring, String::new(), &settings);
            return;
        }
        let every = Duration::from_secs(settings.remote_access_check_interval_seconds.max(30) as u64);
        if settled && due(self.last_remote, every) {
            self.check_remote(&settings, true);
        }
    }

    fn manual(&mut self, retry: bool) {
        let settings = self.core.settings();
        self.core.update_shared(|s| s.remote.busy = true);
        if retry {
            let now = Utc::now();
            let allowed = lock(&self.core.shared).remote.retry_available_at.map(|t| now >= t).unwrap_or(true);
            if !allowed {
                log::info!("Remote access: retry asked for again too soon, ignored.");
            } else if let Some(token) = plex::token() {
                log::info!("Remote access: retry requested from the tray.");
                self.core.update_shared(|s| {
                    s.remote.retry_available_at = Some(now + chrono::Duration::seconds(MANUAL_RETRY_COOLDOWN_SECS))
                });
                match self.api.refresh_reachability(&token) {
                    Ok(()) => {
                        if self.ongoing() {
                            self.core.update_shared(|s| s.remote.retried_at = Some(now));
                            self.record_fix("Retry pressed in the tray", "accepted".into());
                        }
                        // Give Plex a moment to test the connection before looking again.
                        std::thread::sleep(Duration::from_secs(10));
                    }
                    Err(e) => log::warn!("Plex didn't accept the retry request: {e}"),
                }
            }
        }
        if self.plex_up().is_some() {
            self.check_remote(&settings, false);
        }
        self.core.update_shared(|s| s.remote.busy = false);
    }

    /// Look for a Plex update and always record the outcome, so the tray can say "up to date".
    pub fn check_plex_update(&mut self) {
        let installed = lock(&self.core.shared).plex_version.clone();
        let (found, note) = match plex::token() {
            None => (None, "Couldn't check: Plex isn't signed in.".to_string()),
            Some(_) if self.plex_up().is_none() => (None, "Couldn't check: Plex isn't running.".to_string()),
            Some(token) => {
                if let Err(e) = self.api.updater_check(&token) {
                    log::debug!("Plex update check request: {e}");
                }
                // Plex asks plex.tv in the background; give it a moment.
                std::thread::sleep(Duration::from_secs(8));
                match self.api.updater_status(&token) {
                    None => (None, "Couldn't check: Plex didn't answer.".to_string()),
                    Some((None, _)) => (None, format!("Up to date ({installed}).")),
                    Some((Some(v), can_install)) => {
                        let short = v.split('-').next().unwrap_or(&v).to_string();
                        if !installed.is_empty() && short == installed {
                            (None, format!("Up to date ({installed})."))
                        } else if !can_install {
                            (None, format!("Plex {short} is out, but Plex says it can't install it on this PC."))
                        } else {
                            (Some(short.clone()), format!("Plex {short} is available (running {installed})."))
                        }
                    }
                }
            }
        };
        log::info!("Plex update check: {note}");
        let before = lock(&self.core.shared).plex_update.clone();
        if found.is_some() && found != before {
            if let Some(v) = &found {
                self.core.push_event(EventKind::Plex, "Plex update available", &format!("Version {v} can be installed."));
            }
        }
        self.core.update_shared(|s| {
            s.plex_update = found;
            s.plex_update_checked = Some(Utc::now());
            s.plex_update_note = note;
        });
    }

    // ------------------------------------------------------------ health

    fn check_health(&mut self) {
        match self.api.identity() {
            Ok(()) => {
                if self.health_misses > 0 {
                    log::info!("Plex is answering again.");
                }
                self.health_misses = 0;
            }
            Err(e) => {
                self.health_misses += 1;
                log::warn!(
                    "Plex didn't answer the health check: {e} ({} of {HEALTH_MISSES}).",
                    self.health_misses
                );
                if self.health_misses >= HEALTH_MISSES {
                    self.health_misses = 0;
                    log::warn!("Plex has stopped answering, restarting it.");
                    self.core.send_plex(PlexCmd::Restart { reason: StopReason::NotResponding });
                }
            }
        }
    }

    // ------------------------------------------------------------ remote access

    fn ongoing(&self) -> bool {
        lock(&self.core.remote_outages).last().map(|o| o.end.is_none()).unwrap_or(false)
    }

    fn check_remote(&mut self, settings: &Settings, allow_fixes: bool) {
        self.last_remote = Some(Instant::now());
        let now = Utc::now();
        self.core.update_shared(|s| s.remote.last_checked = Some(now));

        let Some(token) = plex::token() else {
            self.set_state(RemoteState::NotSignedIn, String::new(), settings);
            return;
        };
        let account = match self.api.account(&token) {
            Ok(a) => a,
            Err(e) => {
                // Plex didn't answer: the health check deals with that. Not a remote access drop.
                log::debug!("Remote access check: Plex didn't answer ({e}).");
                self.set_state(RemoteState::Unknown, String::new(), settings);
                return;
            }
        };
        self.core.update_shared(|s| s.remote.public_address = account.public_address.clone());
        // "81.2.3.4:32400" → "81.2.3.4"
        let ip = account.public_address.rsplit_once(':').map(|(h, _)| h).unwrap_or(&account.public_address);
        if !ip.is_empty() {
            self.current_ip = ip.trim_matches(['[', ']']).to_string();
        }

        let prefs = self.api.prefs(&token);
        let pref = |id: &str| prefs.as_ref().and_then(|p| p.get(id).cloned());
        let mut enabled = pref("PublishServerOnPlexOnlineKey").map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if let Some(p) = &prefs {
            let manual = p
                .get("ManualPortMappingMode")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let port = p.get("ManualPortMappingPort").cloned().unwrap_or_default();
            let text = if manual {
                format!("Manual: port {}", if port.is_empty() { "32400".to_string() } else { port })
            } else {
                "Automatic (UPnP / NAT-PMP)".to_string()
            };
            self.core.update_shared(|s| {
                s.remote.port_mapping = text;
                s.remote.manual_port = manual;
            });
        }
        if enabled == Some(false) && self.persisted.turned_off_by_service_at.is_some() {
            // The service turned it off as a fix and it didn't come back on: turn it on now.
            log::warn!("Remote access is still off after the service's off/on fix, turning it back on.");
            match self.api.set_pref(&token, "PublishServerOnPlexOnlineKey", "true") {
                Ok(()) => {
                    log::info!("Remote access turned back on.");
                    self.persisted.turned_off_by_service_at = None;
                    self.save_persisted();
                    enabled = None;
                }
                Err(e) => log::error!("Couldn't turn remote access back on ({e}). Will try again at the next check."),
            }
        } else if enabled == Some(true) && self.persisted.turned_off_by_service_at.is_some() {
            self.persisted.turned_off_by_service_at = None;
            self.save_persisted();
        }

        if account.mapping_state.eq_ignore_ascii_case("waiting") {
            self.waiting_since.get_or_insert(now);
        } else {
            self.waiting_since = None;
        }

        let (mut state, mut message) = classify(&account, enabled, self.waiting_since, now);
        if self.persisted.turned_off_by_service_at.is_some() && state == RemoteState::Off {
            state = RemoteState::NotReachable;
            message = "Remote access was left off by a fix; turning it back on".into();
        }
        if state == RemoteState::NotReachable && !self.api.internet_ok() {
            state = RemoteState::InternetDown;
            message = "This PC can't reach plex.tv".into();
        }

        self.set_state(state, message, settings);
        if allow_fixes && state == RemoteState::NotReachable {
            self.try_fixes(settings, &token);
        }
    }

    fn try_fixes(&mut self, settings: &Settings, token: &str) {
        if !settings.remote_access_retry_enabled {
            return;
        }
        let now = Utc::now();
        let Some((fix, at)) = self.next_fix else { return };
        if now < at {
            return;
        }
        match fix {
            Fix::Retry => {
                let down = lock(&self.core.remote_outages)
                    .last()
                    .map(|o| (now - o.start).num_minutes())
                    .unwrap_or(0);
                log::warn!("Remote access has been down for {down} minutes, asking Plex to test its connection again.");
                match self.api.refresh_reachability(token) {
                    Ok(()) => {
                        self.core.update_shared(|s| s.remote.retried_at = Some(now));
                        self.record_fix("Asked Plex to test its connection again", "accepted".into());
                    }
                    Err(e) => {
                        log::warn!("Plex didn't accept the retry request: {e}");
                        self.record_fix("Asked Plex to test its connection again", format!("failed: {e}"));
                    }
                }
                self.next_fix = if settings.remote_access_restart_enabled {
                    Some((Fix::Toggle, now + chrono::Duration::minutes(TOGGLE_AFTER_RETRY_MINS)))
                } else {
                    self.next_round(now)
                };
            }
            Fix::Toggle => {
                log::warn!("Remote access is still down after retrying, turning it off and on again.");
                if self.toggle_remote_access(token) {
                    self.core.update_shared(|s| s.remote.restarted_at = Some(Utc::now()));
                    self.record_fix("Turned remote access off and on", "done".into());
                } else {
                    self.record_fix("Turned remote access off and on", "failed".into());
                }
                self.next_fix = self.next_round(Utc::now());
            }
        }
        self.update_next_action(settings);
    }

    fn next_round(&mut self, now: DateTime<Utc>) -> Option<(Fix, DateTime<Utc>)> {
        let wait = backoff_minutes(self.rounds);
        self.rounds += 1;
        log::info!("Remote access: next fix attempt in {wait} minutes if it's still down.");
        Some((Fix::Retry, now + chrono::Duration::minutes(wait)))
    }

    /// Turn remote access off and on, which makes Plex redo its router setup.
    fn toggle_remote_access(&mut self, token: &str) -> bool {
        if let Err(e) = self.api.set_pref(token, "PublishServerOnPlexOnlineKey", "false") {
            log::warn!("Couldn't turn remote access off: {e}");
            return false;
        }
        self.persisted.turned_off_by_service_at = Some(Utc::now());
        self.save_persisted();
        std::thread::sleep(Duration::from_secs(5));
        for attempt in 1..=3 {
            match self.api.set_pref(token, "PublishServerOnPlexOnlineKey", "true") {
                Ok(()) => {
                    self.persisted.turned_off_by_service_at = None;
                    self.save_persisted();
                    return true;
                }
                Err(e) => {
                    log::warn!("Couldn't turn remote access back on (attempt {attempt} of 3): {e}");
                    std::thread::sleep(Duration::from_secs(5));
                }
            }
        }
        log::error!("Remote access was left off. The service will keep trying to turn it back on.");
        false
    }

    /// Note a fix attempt on the drop that's going on.
    fn record_fix(&self, action: &str, result: String) {
        let saved = {
            let mut outages = lock(&self.core.remote_outages);
            match outages.last_mut() {
                Some(o) if o.end.is_none() => {
                    o.fixes.push(FixAttempt { at: Utc::now(), action: action.to_string(), result });
                    true
                }
                _ => false,
            }
        };
        if saved {
            self.core.save_remote_outages();
        }
    }

    /// Record a new state: opens or closes drops and tells the trays.
    fn set_state(&mut self, state: RemoteState, message: String, settings: &Settings) {
        let now = Utc::now();
        let mut event: Option<(String, String)> = None;
        let mut save = false;
        {
            let mut outages = lock(&self.core.remote_outages);
            let open = outages.last().map(|o| o.end.is_none()).unwrap_or(false);
            let (retried, restarted) = {
                let s = lock(&self.core.shared);
                (s.remote.retried_at, s.remote.restarted_at)
            };

            if state.is_down() && !open {
                let cause = if message.is_empty() { state.describe().to_string() } else { message.clone() };
                outages.push(RemoteOutage {
                    start: now,
                    end: None,
                    resolution: Resolution::Ongoing,
                    cause: cause.clone(),
                    public_ip_before: self.last_good_ip.clone(),
                    public_ip_after: String::new(),
                    internet_down: state == RemoteState::InternetDown,
                    fixes: Vec::new(),
                });
                save = true;
                self.rounds = 0;
                self.next_fix = Some((
                    Fix::Retry,
                    now + chrono::Duration::minutes(settings.remote_access_retry_after_minutes.max(1) as i64),
                ));
                self.core.update_shared(|s| {
                    s.remote.retried_at = None;
                    s.remote.restarted_at = None;
                });
                log::warn!("Remote access dropped: {cause}.");
                event = Some(("Remote access dropped".into(), cause));
            } else if state == RemoteState::InternetDown && open {
                if let Some(o) = outages.last_mut() {
                    o.internet_down = true;
                    if o.cause != "Internet down" {
                        o.cause = "Internet down".into();
                        save = true;
                        log::warn!("Remote access: the internet connection is down, not trying fixes until it's back.");
                    }
                }
            } else if open && matches!(state, RemoteState::Reachable | RemoteState::PlexNotRunning | RemoteState::Off) {
                if let Some(o) = outages.last_mut() {
                    o.end = Some(now);
                    o.public_ip_after = self.current_ip.clone();
                    if !o.public_ip_before.is_empty() && !o.public_ip_after.is_empty() && o.public_ip_before != o.public_ip_after {
                        log::info!(
                            "Your public IP address changed during the drop ({} → {}).",
                            o.public_ip_before,
                            o.public_ip_after
                        );
                    }
                    o.resolution = match state {
                        RemoteState::PlexNotRunning => Resolution::PlexStopped,
                        RemoteState::Off => Resolution::TurnedOff,
                        _ if restarted.is_some() => Resolution::FixedByRemoteAccessRestart,
                        _ if retried.is_some() => Resolution::FixedByRetry,
                        _ => Resolution::CameBackByItself,
                    };
                    let mins = (now - o.start).num_minutes();
                    log::info!("Remote access is back after {mins} minutes ({}).", o.resolution.describe());
                    if state == RemoteState::Reachable {
                        event = Some((
                            "Remote access is back".into(),
                            format!("Down for {} — {}", pms_common::format_duration((now - o.start).num_seconds()), o.resolution.describe()),
                        ));
                    }
                }
                save = true;
                self.next_fix = None;
                self.rounds = 0;
            }

            let since = match (state.is_down(), outages.last()) {
                (true, Some(o)) if o.end.is_none() => Some(o.start),
                _ => None,
            };
            let last_end = outages.iter().rev().find_map(|o| o.end);
            drop(outages);

            self.core.update_shared(|s| {
                let changed = s.remote.state != state;
                if state.is_down() {
                    s.remote.since = since.or(s.remote.since);
                } else if state == RemoteState::Reachable && (changed || s.remote.since.is_none()) {
                    s.remote.since = Some(last_end.unwrap_or(now));
                } else if changed {
                    s.remote.since = Some(now);
                }
                s.remote.state = state;
                s.remote.message = message.clone();
                if !state.is_down() {
                    s.remote.retried_at = None;
                    s.remote.restarted_at = None;
                }
            });
        }
        if save {
            self.core.save_remote_outages();
        }
        if !state.is_down() {
            self.next_fix = None;
        }
        if state == RemoteState::Reachable && !self.current_ip.is_empty() {
            self.last_good_ip = self.current_ip.clone();
        }
        self.update_next_action(settings);
        if let Some((title, body)) = event {
            if settings.remote_access_notify {
                self.core.push_event(EventKind::RemoteAccess, &title, &body);
            }
        }
    }

    fn update_next_action(&self, settings: &Settings) {
        let state = lock(&self.core.shared).remote.state;
        let (text, at) = match (state, self.next_fix) {
            (RemoteState::InternetDown, _) => ("Waiting for the internet connection".to_string(), None),
            (RemoteState::NotReachable, Some((fix, at))) if settings.remote_access_retry_enabled => (
                match fix {
                    Fix::Retry => "Ask Plex to test its connection again".to_string(),
                    Fix::Toggle => "Turn remote access off and on".to_string(),
                },
                Some(at),
            ),
            _ => (String::new(), None),
        };
        self.core.update_shared(|s| {
            s.remote.next_action = text;
            s.remote.next_action_at = at;
        });
    }
}

fn due(last: Option<Instant>, every: Duration) -> bool {
    last.map(|t| t.elapsed() >= every).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(state: &str, err: &str) -> Account {
        Account { sign_in_state: "ok".into(), mapping_state: state.into(), mapping_error: err.into(), ..Default::default() }
    }

    #[test]
    fn mapped_with_error_is_down() {
        let now = Utc::now();
        assert_eq!(classify(&acct("mapped", ""), Some(true), None, now).0, RemoteState::Reachable);
        assert_eq!(classify(&acct("mapped", "unreachable"), Some(true), None, now).0, RemoteState::NotReachable);
        assert_eq!(classify(&acct("mapped", "publisherror"), Some(true), None, now).0, RemoteState::NotReachable);
    }

    #[test]
    fn long_waiting_is_down() {
        let now = Utc::now();
        let a = acct("waiting", "");
        assert_eq!(classify(&a, Some(true), Some(now), now).0, RemoteState::Waiting);
        let old = now - chrono::Duration::minutes(11);
        assert_eq!(classify(&a, Some(true), Some(old), now).0, RemoteState::NotReachable);
    }

    #[test]
    fn off_beats_mapping() {
        assert_eq!(classify(&acct("failed", ""), Some(false), None, Utc::now()).0, RemoteState::Off);
    }

    #[test]
    fn backoff_caps_at_four_hours() {
        assert_eq!(backoff_minutes(0), 30);
        assert_eq!(backoff_minutes(1), 60);
        assert_eq!(backoff_minutes(2), 120);
        assert_eq!(backoff_minutes(3), 240);
        assert_eq!(backoff_minutes(9), 240);
    }
}
