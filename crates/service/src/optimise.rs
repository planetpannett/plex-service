//! The Optimise section: database maintenance and clean-up, by hand or on a schedule.
//!
//! Quick optimise is Plex's own "Optimize Database" (Plex keeps running).
//! Deep clean stops Plex, backs up the databases, checks them for damage and then compacts
//! them (VACUUM) and rebuilds their indexes (REINDEX) with Plex's own SQLite tool, which
//! knows Plex's custom text sorting. Plex's own button doesn't do this.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use pms_common::{
    format_bytes, format_duration, BackupInfo, EventKind, OptimiseInfo, OptimiseRun, OptimiseTask, PlexState, Settings,
};
use serde::{Deserialize, Serialize};

use crate::state::{lock, read_json, write_json, Core};
use crate::plex::{self, PlexCmd, StopReason};
use crate::plexapi::PlexApi;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const HISTORY_FILE: &str = "OptimiseHistory.json";
const BACKUP_DIR: &str = "Database Backups";
const LIBRARY_DB: &str = "com.plexapp.plugins.library.db";
const BLOBS_DB: &str = "com.plexapp.plugins.library.blobs.db";
const PREFS_FILE: &str = "Preferences.xml";
const REG_FILE: &str = "PlexSettings.reg";
/// Details written next to each backup (new in 2.0.2).
const MANIFEST_FILE: &str = "backup.json";

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Manifest {
    reason: String,
    plex_version: String,
    db_size: u64,
    blobs_size: u64,
    includes_settings: bool,
    integrity_ok: Option<bool>,
}
/// Wait this long for playback to finish before giving up on a deep clean.
const WAIT_FOR_VIEWERS: Duration = Duration::from_secs(30 * 60);
/// A scheduled run may start up to this long after its time (waiting for viewers to finish).
const SCHEDULE_WINDOW_HOURS: i64 = 6;

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct History {
    last_scheduled_slot: Option<DateTime<Utc>>,
    last_deep_clean: Option<DateTime<Utc>>,
    last_update_attempt: Option<DateTime<Utc>>,
    runs: Vec<OptimiseRun>,
}

fn history_path(core: &Core) -> PathBuf {
    core.data_dir.join(HISTORY_FILE)
}

fn load_history(core: &Core) -> History {
    read_json(&history_path(core)).unwrap_or_default()
}

fn save_history(core: &Core, h: &mut History) {
    if h.runs.len() > 50 {
        let excess = h.runs.len() - 50;
        h.runs.drain(..excess);
    }
    if let Err(e) = write_json(&history_path(core), h) {
        log::warn!("Couldn't save optimise history: {e}");
    }
}

fn databases_dir() -> PathBuf {
    plex::data_dir().join("Plug-in Support").join("Databases")
}

fn photo_cache_dir() -> PathBuf {
    plex::data_dir().join("Cache").join("PhotoTranscoder")
}

fn transcode_dir(api: &PlexApi) -> PathBuf {
    if let Some(custom) = plex::token()
        .and_then(|t| api.pref(&t, "TranscoderTempDirectory"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(custom).join("Transcode");
    }
    plex::data_dir().join("Cache").join("Transcode")
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn sqlite_path(core: &Core) -> Option<PathBuf> {
    let exe = lock(&core.shared).plex_exe.clone()
        .or_else(|| plex::find_plex_exe(&core.settings(), &core.data_dir))?;
    plex::plex_sqlite(&exe)
}

/// Run Plex's SQLite tool on a database and return what it printed.
fn run_sqlite(sqlite: &Path, db: &Path, sql: &str, read_only: bool) -> Result<String, String> {
    let mut cmd = Command::new(sqlite);
    if read_only {
        cmd.arg("-readonly");
    }
    let out = cmd
        .arg(db)
        .arg(sql)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("couldn't run Plex SQLite: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() && stderr.is_empty() {
        Ok(stdout)
    } else if out.status.success() {
        log::debug!("Plex SQLite: {stderr}");
        Ok(stdout)
    } else {
        Err(if stderr.is_empty() { format!("Plex SQLite failed ({})", out.status) } else { stderr })
    }
}

/// Delete everything inside a folder (not the folder). Returns bytes freed.
fn clear_folder(dir: &Path) -> u64 {
    let before = pms_common::win::dir_size(dir);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
        }
    }
    before.saturating_sub(pms_common::win::dir_size(dir))
}

// ---------------------------------------------------------------- info for the tray

pub fn info(core: &Core) -> OptimiseInfo {
    let api = PlexApi::new();
    let dbs = databases_dir();
    let db = dbs.join(LIBRARY_DB);
    let db_size = file_size(&db) + file_size(&dbs.join(format!("{LIBRARY_DB}-wal")));
    let blobs_size = file_size(&dbs.join(BLOBS_DB));
    let sqlite = sqlite_path(core);
    let free_percent = sqlite.as_ref().and_then(|s| {
        let out = run_sqlite(s, &db, "PRAGMA page_count; PRAGMA freelist_count;", true).ok()?;
        let nums: Vec<f64> = out.lines().filter_map(|l| l.trim().parse().ok()).collect();
        match nums.as_slice() {
            [pages, free] if *pages > 0.0 => Some((free / pages * 100.0) as f32),
            _ => None,
        }
    });
    let history = load_history(core);
    let (task, watching) = {
        let s = lock(&core.shared);
        (s.task.clone(), s.watching)
    };
    OptimiseInfo {
        db_size,
        blobs_size,
        free_percent,
        last_deep_clean: history.last_deep_clean,
        photo_cache_size: pms_common::win::dir_size(&photo_cache_dir()),
        transcode_size: pms_common::win::dir_size(&transcode_dir(&api)),
        backups: list_backups(core),
        history: history.runs.iter().rev().take(20).cloned().collect(),
        sqlite_found: sqlite.is_some(),
        task,
        watching,
        backup_dir: backups_root(core).to_string_lossy().to_string(),
        default_backup_dir: core.data_dir.join(BACKUP_DIR).to_string_lossy().to_string(),
        plex_version: lock(&core.shared).plex_version.clone(),
    }
}

/// The chosen backup folder, or "…\Plex Service\Database Backups".
fn backups_root(core: &Core) -> PathBuf {
    let chosen = core.settings().optimise.backup_folder;
    if chosen.trim().is_empty() {
        core.data_dir.join(BACKUP_DIR)
    } else {
        PathBuf::from(chosen.trim())
    }
}

fn list_backups(core: &Core) -> Vec<BackupInfo> {
    let mut list: Vec<BackupInfo> = std::fs::read_dir(backups_root(core))
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| {
                    let dir = e.path();
                    let m: Manifest = read_json(&dir.join(MANIFEST_FILE)).unwrap_or_else(|| Manifest {
                        // Backups from before 2.0.2 were all taken before a deep clean.
                        reason: "before deep clean".into(),
                        db_size: file_size(&dir.join(LIBRARY_DB)),
                        blobs_size: file_size(&dir.join(BLOBS_DB)),
                        includes_settings: dir.join(PREFS_FILE).exists() || dir.join(REG_FILE).exists(),
                        ..Default::default()
                    });
                    BackupInfo {
                        name: e.file_name().to_string_lossy().to_string(),
                        created: e.metadata().ok().and_then(|m| m.created().ok()).map(DateTime::<Utc>::from),
                        size: pms_common::win::dir_size(&dir),
                        reason: m.reason,
                        plex_version: m.plex_version,
                        db_size: m.db_size,
                        blobs_size: m.blobs_size,
                        includes_settings: m.includes_settings,
                        integrity_ok: m.integrity_ok,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    list.sort_by(|a, b| b.name.cmp(&a.name));
    list
}

// ---------------------------------------------------------------- running tasks

fn set_task(core: &Core, text: Option<String>) {
    if let Some(t) = &text {
        log::info!("Optimise: {t}");
    }
    core.update_shared(|s| s.task = text);
}

/// Start tasks in the background. Fails if something is already running.
pub fn start(core: &Arc<Core>, tasks: Vec<OptimiseTask>, trigger: &'static str) -> Result<(), String> {
    {
        let mut s = lock(&core.shared);
        if let Some(t) = &s.task {
            return Err(format!("Already running: {t}"));
        }
        s.task = Some("Starting…".into());
    }
    let core = core.clone();
    std::thread::Builder::new()
        .name("optimise".into())
        .spawn(move || {
            run_tasks(&core, &tasks, trigger);
            set_task(&core, None);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn run_tasks(core: &Arc<Core>, tasks: &[OptimiseTask], trigger: &str) {
    let api = PlexApi::new();
    let started = Utc::now();
    let mut parts: Vec<String> = Vec::new();
    let mut freed: u64 = 0;
    let mut ok = true;
    let mut deep = false;
    let mut stopped_secs = None;
    let mut db_after = None;
    let mut integrity = None;

    for task in tasks {
        let result = match task {
            OptimiseTask::Quick => quick(core, &api),
            OptimiseTask::EmptyTrash => empty_trash(core, &api),
            OptimiseTask::CleanBundles => clean_bundles(core, &api),
            OptimiseTask::ClearPhotoCache => {
                set_task(core, Some("Clearing the photo and artwork cache".into()));
                let n = clear_folder(&photo_cache_dir());
                freed += n;
                Ok(format!("photo cache {} freed", format_bytes(n)))
            }
            OptimiseTask::ClearTranscodeTemp => {
                let watching = plex::token().and_then(|t| api.sessions(&t));
                if watching.unwrap_or(0) > 0 {
                    Err("leftover transcoder files skipped: someone is watching".to_string())
                } else {
                    set_task(core, Some("Clearing leftover transcoder files".into()));
                    let n = clear_folder(&transcode_dir(&api));
                    freed += n;
                    Ok(format!("transcoder files {} freed", format_bytes(n)))
                }
            }
            OptimiseTask::DeepClean => {
                deep = true;
                match deep_clean(core, &api) {
                    Ok((text, secs, saved, after)) => {
                        stopped_secs = Some(secs);
                        freed += saved;
                        db_after = Some(after);
                        integrity = Some(true);
                        Ok(text)
                    }
                    Err(e) => {
                        if e.contains(" is damaged") {
                            integrity = Some(false);
                        }
                        Err(e)
                    }
                }
            }
        };
        match result {
            Ok(text) => parts.push(text),
            Err(e) => {
                log::warn!("Optimise: {}: {e}", task.describe());
                parts.push(format!("{}: {e}", task.describe()));
                ok = false;
            }
        }
    }

    let summary = parts.join(" · ");
    log::info!("Optimise finished ({trigger}): {summary}");
    let mut h = load_history(core);
    if deep && ok {
        h.last_deep_clean = Some(Utc::now());
    }
    h.runs.push(OptimiseRun {
        started,
        finished: Utc::now(),
        trigger: trigger.to_string(),
        summary: summary.clone(),
        freed_bytes: freed,
        deep_clean: deep,
        plex_stopped_secs: stopped_secs,
        ok,
        db_size_after: db_after,
        integrity_ok: integrity,
    });
    save_history(core, &mut h);
    core.push_event(
        EventKind::Optimise,
        if ok { "Optimise finished" } else { "Optimise finished with problems" },
        &summary,
    );
}

fn need_token() -> Result<String, String> {
    plex::token().ok_or_else(|| "Plex isn't signed in".to_string())
}

fn need_running(core: &Core) -> Result<(), String> {
    if core.plex_state() == PlexState::Running {
        Ok(())
    } else {
        Err("Plex isn't running".into())
    }
}

fn is_maintenance(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    ["optimi", "clean", "bundle", "trash", "database", "vacuum"].iter().any(|k| t.contains(k))
}

/// Plex runs these jobs in the background: wait until it reports they're finished,
/// showing its progress in the tray meanwhile. Returns how long it took.
fn wait_for_plex_jobs(core: &Core, api: &PlexApi, token: &str, label: &str, max: Duration) -> Result<Duration, String> {
    let start = Instant::now();
    std::thread::sleep(Duration::from_secs(3));
    let mut quiet_checks = 0;
    loop {
        match api.activities(token) {
            Some(list) => {
                let busy: Vec<&(String, String, i32)> = list.iter().filter(|(_, t, _)| is_maintenance(t)).collect();
                match busy.first() {
                    None => {
                        quiet_checks += 1;
                        if quiet_checks >= 2 {
                            return Ok(start.elapsed());
                        }
                    }
                    Some((_, title, progress)) => {
                        quiet_checks = 0;
                        set_task(
                            core,
                            Some(if *progress >= 0 {
                                format!("{label}: {title} ({progress}%)")
                            } else {
                                format!("{label}: {title}")
                            }),
                        );
                    }
                }
            }
            // Plex doesn't report its jobs (older version): give it a moment and carry on.
            None => {
                std::thread::sleep(Duration::from_secs(10));
                return Ok(start.elapsed());
            }
        }
        if start.elapsed() > max {
            return Err(format!(
                "still running in Plex after {} minutes; it will finish in the background",
                max.as_secs() / 60
            ));
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

fn library_db_size() -> u64 {
    let dbs = databases_dir();
    file_size(&dbs.join(LIBRARY_DB)) + file_size(&dbs.join(format!("{LIBRARY_DB}-wal")))
}

fn quick(core: &Core, api: &PlexApi) -> Result<String, String> {
    need_running(core)?;
    let token = need_token()?;
    let before = library_db_size();
    set_task(core, Some("Quick optimise: asking Plex to optimise its database".into()));
    api.put("/library/optimize?async=1", &token).map_err(|e| e.to_string())?;
    let took = wait_for_plex_jobs(core, api, &token, "Quick optimise", Duration::from_secs(60 * 60))?;
    let after = library_db_size();
    Ok(format!(
        "quick optimise done in {} · database {} → {}",
        format_duration(took.as_secs() as i64),
        format_bytes(before),
        format_bytes(after)
    ))
}

/// Empties the trash only in libraries whose folders can all be reached. If a NAS or mapped
/// drive is offline, Plex sees everything on it as missing, and emptying the trash would remove
/// those items along with their custom artwork, edits and watch history.
fn empty_trash(core: &Core, api: &PlexApi) -> Result<String, String> {
    need_running(core)?;
    let token = need_token()?;
    set_task(core, Some("Emptying library trash".into()));
    let sections = api.section_locations(&token).ok_or("Plex didn't list its libraries")?;
    let mut emptied = 0;
    let mut skipped: Vec<String> = Vec::new();
    for (key, title, folders) in &sections {
        let missing: Vec<&String> = folders.iter().filter(|f| !Path::new(f.as_str()).exists()).collect();
        if !missing.is_empty() {
            log::warn!(
                "Not emptying the trash in '{title}': {} can't be reached, so its items would be removed with their artwork and watch history.",
                missing.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", ")
            );
            skipped.push(title.clone());
            continue;
        }
        if api.put(&format!("/library/sections/{key}/emptyTrash"), &token).is_ok() {
            emptied += 1;
        }
    }
    if emptied > 0 {
        wait_for_plex_jobs(core, api, &token, "Empty library trash", Duration::from_secs(30 * 60))?;
    }
    let mut text = format!("trash emptied in {emptied} of {} libraries", sections.len());
    if !skipped.is_empty() {
        text.push_str(&format!(" (skipped {}: a folder was offline)", skipped.join(", ")));
    }
    Ok(text)
}

fn clean_bundles(core: &Core, api: &PlexApi) -> Result<String, String> {
    need_running(core)?;
    let token = need_token()?;
    set_task(core, Some("Cleaning old bundles".into()));
    api.put("/library/clean/bundles?async=1", &token).map_err(|e| e.to_string())?;
    let took = wait_for_plex_jobs(core, api, &token, "Clean old bundles", Duration::from_secs(60 * 60))?;
    Ok(format!("old bundles cleaned in {}", format_duration(took.as_secs() as i64)))
}

/// Wait until nobody is watching (up to `WAIT_FOR_VIEWERS`).
fn wait_for_viewers(core: &Core, api: &PlexApi, what: &str) -> Result<(), String> {
    let Some(token) = plex::token() else { return Ok(()) };
    let start = Instant::now();
    loop {
        match api.sessions(&token) {
            Some(n) if n > 0 => {
                if start.elapsed() > WAIT_FOR_VIEWERS {
                    return Err(format!("{n} still watching after 30 minutes, not stopping Plex"));
                }
                set_task(core, Some(format!("{what}: waiting for playback to finish ({n} watching)")));
                std::thread::sleep(Duration::from_secs(60));
            }
            Some(_) => return Ok(()),
            // No answer. If Plex isn't running nobody can be watching; if it is, someone may be.
            None if core.plex_state() != PlexState::Running => return Ok(()),
            None => {
                if start.elapsed() > WAIT_FOR_VIEWERS {
                    return Err("Plex didn't say whether anyone is watching for 30 minutes, not stopping it".into());
                }
                set_task(core, Some(format!("{what}: waiting for Plex to say whether anyone is watching")));
                std::thread::sleep(Duration::from_secs(30));
            }
        }
    }
}

fn stop_plex(core: &Core, reason: StopReason) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    if !core.send_plex(PlexCmd::Stop { reason, done: Some(tx) }) {
        return Err("couldn't ask Plex to stop".into());
    }
    rx.recv_timeout(Duration::from_secs(120)).map_err(|_| "Plex didn't stop in time".to_string())
}

fn db_files(dir: &Path, db: &str) -> Vec<PathBuf> {
    [db.to_string(), format!("{db}-wal"), format!("{db}-shm")]
        .iter()
        .map(|n| dir.join(n))
        .filter(|p| p.exists())
        .collect()
}

/// Copy the databases and Plex's settings to a new backup folder. `prune` deletes the oldest
/// backups beyond the number to keep.
fn backup(core: &Core, dbs: &Path, reason: &str, prune: bool) -> Result<PathBuf, String> {
    let name = Local::now().format("%Y-%m-%d_%H%M%S").to_string();
    let dest = backups_root(core).join(&name);
    std::fs::create_dir_all(&dest).map_err(|e| format!("couldn't create the backup folder: {e}"))?;
    for db in [LIBRARY_DB, BLOBS_DB] {
        for file in db_files(dbs, db) {
            let to = dest.join(file.file_name().unwrap_or_default());
            std::fs::copy(&file, &to).map_err(|e| format!("couldn't back up {}: {e}", file.display()))?;
        }
    }
    // Plex's own settings too, so a restore brings back the whole server set-up.
    let prefs = plex::data_dir().join(PREFS_FILE);
    if prefs.exists() {
        if let Err(e) = std::fs::copy(&prefs, dest.join(PREFS_FILE)) {
            log::warn!("Couldn't back up Plex's Preferences.xml: {e}");
        }
    }
    match Command::new("reg.exe")
        .arg("export")
        .arg(format!(r"HKCU\{}", pms_common::PLEX_REG_KEY))
        .arg(dest.join(REG_FILE))
        .arg("/y")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(out) if out.status.success() => {}
        Ok(out) => log::warn!("Couldn't back up Plex's registry settings: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Err(e) => log::warn!("Couldn't back up Plex's registry settings: {e}"),
    }
    let manifest = Manifest {
        reason: reason.to_string(),
        plex_version: lock(&core.shared).plex_version.clone(),
        db_size: file_size(&dest.join(LIBRARY_DB)),
        blobs_size: file_size(&dest.join(BLOBS_DB)),
        includes_settings: dest.join(PREFS_FILE).exists() || dest.join(REG_FILE).exists(),
        integrity_ok: None,
    };
    if let Err(e) = write_json(&dest.join(MANIFEST_FILE), &manifest) {
        log::warn!("Couldn't write the backup's details: {e}");
    }
    // Keep only the newest N backups.
    if prune {
        let keep = core.settings().optimise.backups_to_keep.max(1) as usize;
        for old in list_backups(core).into_iter().skip(keep) {
            let _ = std::fs::remove_dir_all(backups_root(core).join(&old.name));
        }
    }
    Ok(dest)
}

fn restore_files(from: &Path, dbs: &Path) -> Result<(), String> {
    for db in [LIBRARY_DB, BLOBS_DB] {
        if !from.join(db).exists() {
            continue;
        }
        // Remove the live -wal/-shm so they can't be replayed onto the restored file.
        for f in db_files(dbs, db) {
            let _ = std::fs::remove_file(f);
        }
        for f in db_files(from, db) {
            let to = dbs.join(f.file_name().unwrap_or_default());
            std::fs::copy(&f, &to).map_err(|e| format!("couldn't restore {}: {e}", to.display()))?;
        }
    }
    Ok(())
}

/// Put Plex's own settings back from a backup (Preferences.xml and its registry settings).
fn restore_plex_settings(from: &Path) {
    let prefs = from.join(PREFS_FILE);
    if prefs.exists() {
        if let Err(e) = std::fs::copy(&prefs, plex::data_dir().join(PREFS_FILE)) {
            log::warn!("Couldn't restore Preferences.xml: {e}");
        }
    }
    let reg = from.join(REG_FILE);
    if reg.exists() {
        match Command::new("reg.exe").arg("import").arg(&reg).creation_flags(CREATE_NO_WINDOW).output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => log::warn!("Couldn't restore Plex's registry settings: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Err(e) => log::warn!("Couldn't restore Plex's registry settings: {e}"),
        }
    }
}

/// Note the integrity check's result in a backup's details.
fn set_backup_integrity(dir: &Path, ok: bool) {
    let path = dir.join(MANIFEST_FILE);
    let mut m: Manifest = read_json(&path).unwrap_or_default();
    m.integrity_ok = Some(ok);
    let _ = write_json(&path, &m);
}

/// (summary, seconds Plex was stopped, bytes saved, library database size afterwards)
fn deep_clean(core: &Arc<Core>, api: &PlexApi) -> Result<(String, u64, u64, u64), String> {
    let sqlite = sqlite_path(core).ok_or("Plex's SQLite tool (Plex SQLite.exe) wasn't found next to Plex")?;
    let dbs = databases_dir();
    let lib = dbs.join(LIBRARY_DB);
    if !lib.exists() {
        return Err(format!("the library database wasn't found at {}", lib.display()));
    }
    let before = file_size(&lib) + file_size(&dbs.join(BLOBS_DB));
    let backup_on = core.settings().optimise.backup_enabled;
    let backup_to = backups_root(core);
    // VACUUM needs room for a full copy of the database next to it…
    let needed = before + 500 * 1024 * 1024;
    if let Some(free) = pms_common::win::disk_free(&dbs) {
        if free < needed {
            return Err(format!(
                "not enough free disk space for the database ({} free, about {} needed)",
                format_bytes(free),
                format_bytes(needed)
            ));
        }
    }
    // …and the backup needs room where it goes.
    if backup_on {
        let _ = std::fs::create_dir_all(&backup_to);
        if let Some(free) = pms_common::win::disk_free(&backup_to) {
            if free < before + 100 * 1024 * 1024 {
                return Err(format!(
                    "not enough free space for the backup in {} ({} free, about {} needed)",
                    backup_to.display(),
                    format_bytes(free),
                    format_bytes(before)
                ));
            }
        }
    }

    wait_for_viewers(core, api, "Deep clean")?;
    let was_running = core.plex_state() == PlexState::Running;

    set_task(core, Some("Deep clean: stopping Plex".into()));
    let stopped_at = Instant::now();
    stop_plex(core, StopReason::DeepClean)?;

    let result = (|| -> Result<String, String> {
        let backup_dir = if backup_on {
            set_task(core, Some("Deep clean: backing up the database".into()));
            Some(backup(core, &dbs, "before deep clean", true)?)
        } else {
            log::info!("Deep clean: backups are turned off, none taken.");
            None
        };
        let backup_note = match &backup_dir {
            Some(d) => format!("Backup: {}", d.display()),
            None => "No backup was taken (backups are off).".to_string(),
        };

        for db in [LIBRARY_DB, BLOBS_DB] {
            let path = dbs.join(db);
            if !path.exists() {
                continue;
            }
            set_task(core, Some(format!("Deep clean: checking {db} for damage")));
            let check = run_sqlite(&sqlite, &path, "PRAGMA integrity_check;", false)?;
            if let Some(b) = &backup_dir {
                set_backup_integrity(b, check.trim() == "ok");
            }
            if check.trim() != "ok" {
                let first = check.lines().next().unwrap_or("").to_string();
                return Err(format!(
                    "{db} is damaged ({first}). It was left as it was; ChuckPa's DBRepair can repair it. {backup_note}"
                ));
            }
        }

        for db in [LIBRARY_DB, BLOBS_DB] {
            let path = dbs.join(db);
            if !path.exists() {
                continue;
            }
            set_task(core, Some(format!("Deep clean: compacting {db}")));
            let step = run_sqlite(&sqlite, &path, "PRAGMA wal_checkpoint(TRUNCATE); VACUUM;", false)
                .and_then(|_| {
                    set_task(core, Some(format!("Deep clean: rebuilding the indexes of {db}")));
                    run_sqlite(&sqlite, &path, "REINDEX;", false)
                });
            if let Err(e) = step {
                return match &backup_dir {
                    Some(b) => {
                        log::error!("Deep clean failed on {db}: {e}. Putting the backup back.");
                        restore_files(b, &dbs)?;
                        Err(format!("{db}: {e} (the backup was put back)"))
                    }
                    None => {
                        log::error!("Deep clean failed on {db}: {e}. No backup to put back.");
                        Err(format!("{db}: {e} (no backup was taken; SQLite leaves the database as it was when compacting fails)"))
                    }
                };
            }
        }
        Ok(String::new())
    })();

    set_task(core, Some("Deep clean: starting Plex".into()));
    if was_running {
        core.send_plex(PlexCmd::Start);
    }
    let secs = stopped_at.elapsed().as_secs();
    let _ = result?;

    let after = file_size(&lib) + file_size(&dbs.join(BLOBS_DB));
    let saved = before.saturating_sub(after);
    let lib_after = file_size(&lib);
    Ok((
        format!(
            "deep clean · database {} → {} · Plex stopped {}",
            format_bytes(before),
            format_bytes(after),
            format_duration(secs as i64)
        ),
        secs,
        saved,
        lib_after,
    ))
}

/// Put a backup back (Plex is stopped while it's done).
pub fn restore(core: &Arc<Core>, name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['\\', '/', ':']) || name.contains("..") {
        return Err("invalid backup name".into());
    }
    let from = backups_root(core).join(name);
    if !from.join(LIBRARY_DB).exists() {
        return Err("that backup wasn't found".into());
    }
    {
        let mut s = lock(&core.shared);
        if let Some(t) = &s.task {
            return Err(format!("Already running: {t}"));
        }
        s.task = Some("Restoring a database backup".into());
    }
    let core2 = core.clone();
    let name = name.to_string();
    std::thread::spawn(move || {
        let was_running = core2.plex_state() == PlexState::Running;
        let result = stop_plex(&core2, StopReason::Restore).and_then(|_| {
            // Keep what's there now, so the restore can be undone. Not pruned: that could
            // delete the backup being restored.
            set_task(&core2, Some("Restoring: backing up the current database first".into()));
            let dbs = databases_dir();
            match backup(&core2, &dbs, "before restoring a backup", false) {
                Ok(d) => log::info!("Current database backed up to {} before restoring.", d.display()),
                Err(e) => return Err(format!("couldn't back up the current database first, so nothing was restored: {e}")),
            }
            set_task(&core2, Some("Restoring a database backup".into()));
            restore_files(&from, &dbs)?;
            restore_plex_settings(&from);
            Ok(())
        });
        if was_running {
            core2.send_plex(PlexCmd::Start);
        }
        match result {
            Ok(()) => {
                log::info!("Database backup {name} restored.");
                core2.push_event(EventKind::Optimise, "Backup restored", &format!("Database backup {name} was put back."));
            }
            Err(e) => {
                log::error!("Restoring backup {name} failed: {e}");
                core2.push_event(EventKind::Optimise, "Restore failed", &e);
            }
        }
        set_task(&core2, None);
    });
    Ok(())
}

// ---------------------------------------------------------------- schedule

/// The most recent scheduled time at or before `now` (local time).
fn latest_slot(settings: &Settings, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let (h, m) = settings.optimise.time();
    let want = settings.optimise.schedule_day.clamp(0, 6) as i64; // 0 = Sunday
    let today = now.weekday().num_days_from_sunday() as i64;
    let back = (today - want).rem_euclid(7);
    let date = now.date_naive() - chrono::Duration::days(back);
    let naive = date.and_hms_opt(h, m, 0)?;
    let mut slot = Local.from_local_datetime(&naive).earliest()?;
    if slot > now {
        let naive = (date - chrono::Duration::days(7)).and_hms_opt(h, m, 0)?;
        slot = Local.from_local_datetime(&naive).earliest()?;
    }
    Some(slot)
}

pub fn spawn_scheduler(core: Arc<Core>) {
    std::thread::Builder::new()
        .name("optimise-schedule".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(60));
            schedule_tick(&core);
            update_tick(&core);
            crate::updater::tick(&core);
        })
        .ok();
}

fn schedule_tick(core: &Arc<Core>) {
    let settings = core.settings();
    if !settings.optimise.schedule_enabled {
        return;
    }
    let now = Local::now();
    let Some(slot) = latest_slot(&settings, now) else { return };
    let slot_utc = slot.with_timezone(&Utc);
    let mut h = load_history(core);
    if h.last_scheduled_slot.map(|l| l >= slot_utc).unwrap_or(false) {
        return;
    }
    if (now - slot).num_hours() >= SCHEDULE_WINDOW_HOURS {
        // Missed (PC off, or people watching all night): wait for next week.
        log::info!("Scheduled maintenance for {} was missed; it will run next week.", slot.format("%a %d %b %H:%M"));
        h.last_scheduled_slot = Some(slot_utc);
        save_history(core, &mut h);
        return;
    }
    if core.plex_state() != PlexState::Running || lock(&core.shared).task.is_some() {
        return;
    }
    if lock(&core.shared).watching.unwrap_or(0) > 0 {
        return; // Try again next minute.
    }

    let mut tasks = vec![
        OptimiseTask::Quick,
        OptimiseTask::EmptyTrash,
        OptimiseTask::CleanBundles,
        OptimiseTask::ClearTranscodeTemp,
    ];
    if settings.optimise.clear_photo_cache {
        tasks.push(OptimiseTask::ClearPhotoCache);
    }
    let deep_due = h
        .last_deep_clean
        .map(|d| (Utc::now() - d).num_days() >= 27)
        .unwrap_or(true);
    if settings.optimise.monthly_deep_clean && deep_due {
        // Deep clean first, then Plex's own optimise once it's back up isn't needed: VACUUM covers it.
        tasks = vec![
            OptimiseTask::EmptyTrash,
            OptimiseTask::CleanBundles,
            OptimiseTask::ClearTranscodeTemp,
            OptimiseTask::DeepClean,
        ];
        if settings.optimise.clear_photo_cache {
            tasks.insert(3, OptimiseTask::ClearPhotoCache);
        }
    }
    h.last_scheduled_slot = Some(slot_utc);
    save_history(core, &mut h);
    log::info!("Starting scheduled maintenance.");
    if let Err(e) = start(core, tasks, "Scheduled") {
        log::warn!("Scheduled maintenance didn't start: {e}");
    }
}

/// Install a Plex update by itself, once a day at the maintenance time, when nobody is watching.
fn update_tick(core: &Arc<Core>) {
    let settings = core.settings();
    if !settings.plex_update_auto {
        return;
    }
    let (version, watching, busy) = {
        let s = lock(&core.shared);
        (s.plex_update.clone(), s.watching.unwrap_or(0), s.task.is_some())
    };
    let Some(version) = version else { return };
    if core.plex_state() != PlexState::Running || busy || watching > 0 {
        return;
    }
    let now = Local::now();
    let (h, m) = settings.optimise.time();
    let Some(today) = now.date_naive().and_hms_opt(h, m, 0) else { return };
    let Some(slot) = Local.from_local_datetime(&today).earliest() else { return };
    if now < slot || (now - slot).num_hours() >= 3 {
        return;
    }
    let mut h = load_history(core);
    if h.last_update_attempt.map(|t| t.with_timezone(&Local).date_naive() == now.date_naive()).unwrap_or(false) {
        return;
    }
    h.last_update_attempt = Some(Utc::now());
    save_history(core, &mut h);
    let _ = install_plex_update(core, &version, "automatically");
}

/// Ask Plex to install its update. Plex closes itself; the service waits and starts it again.
pub fn install_plex_update(core: &Core, version: &str, how: &str) -> Result<(), String> {
    let token = need_token()?;
    log::info!("Installing Plex Media Server {version} ({how}).");
    PlexApi::new().updater_apply(&token).map_err(|e| {
        let msg = format!("Plex didn't start its update: {e}");
        log::warn!("{msg}");
        msg
    })?;
    core.push_event(EventKind::Update, "Updating Plex", &format!("Installing version {version}."));
    Ok(())
}
