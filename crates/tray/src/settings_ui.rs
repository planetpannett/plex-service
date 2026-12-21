//! The settings window.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use pms_common::ipc::{self, Request, Response};
use pms_common::{AuxiliaryApplication, BackupInfo, DriveMap, OptimiseTask, PlexState, RemoteState, Settings};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use serde::{Deserialize, Serialize};

use crate::{
    background, platform, views, App, AuxEdit, DriveEdit, LogRow, Msg, NotifyRow, SettingsWindow, StatTile, Theme,
    SETTINGS_TITLE,
};

pub struct SettingsCtx {
    pub win: SettingsWindow,
    aux: Rc<VecModel<AuxEdit>>,
    drives: Rc<VecModel<DriveEdit>>,
    loaded: Option<Settings>,
    last_optimise_fetch: Instant,
    last_task: String,
    log_lines: Vec<LogLine>,
    /// When "Check now" was pressed, until the result arrives.
    update_check_asked: Option<chrono::DateTime<chrono::Utc>>,
    /// Drops shown in Recent drops; a row's key is its index here.
    groups: Vec<views::DropGroup>,
    /// What to say when a day in the 31-day chart is clicked.
    day_texts: Vec<String>,
    /// Notifications page: one row per kind (see NOTIFY_ROWS).
    notify_rows: Rc<VecModel<NotifyRow>>,
    /// Backups shown on the Optimise page, for the restore preview.
    backups: Vec<BackupInfo>,
    plex_version: String,
    /// The backup the restore preview is showing.
    restore_name: String,
}

/// Notifications page rows, in this order: (title, caption).
const NOTIFY_ROWS: [(&str, &str); 6] = [
    ("Plex stopped or restarted", "By itself, by the watchdog, or for an update"),
    ("Remote access down / back", "After the drop-grouping time, so blips stay quiet"),
    ("Weekly remote access summary", "Mondays at 09:00"),
    ("Library folders offline", "Plex is waiting for a NAS or drive"),
    ("Optimise finished or failed", "Quick optimise, deep clean and clean-ups"),
    ("Updates", "Plex and this app: available, installing, installed"),
];

/// Example Home Assistant automation for the Notifications page's copy button.
const EXAMPLE_AUTOMATION: &str = r#"alias: Plex Media Server Service notifications
description: Sends Plex Media Server Service notifications to your phone.
triggers:
  - trigger: state
    entity_id: event.plex_media_server_service_notification
conditions:
  - condition: template
    value_template: "{{ trigger.to_state.state not in ['unknown', 'unavailable'] }}"
actions:
  - action: notify.mobile_app_YOUR_PHONE
    data:
      title: "{{ trigger.to_state.attributes.title }}"
      message: "{{ trigger.to_state.attributes.message }}"
mode: queued
"#;

fn notify_rows(n: &pms_common::NotificationSettings) -> Vec<NotifyRow> {
    let pairs = [
        (n.plex_pc, n.plex_ha),
        (n.remote_pc, n.remote_ha),
        (n.weekly_pc, n.weekly_ha),
        (n.folders_pc, n.folders_ha),
        (n.optimise_pc, n.optimise_ha),
        (n.updates_pc, n.updates_ha),
    ];
    NOTIFY_ROWS
        .iter()
        .zip(pairs)
        .map(|((title, caption), (pc, ha))| NotifyRow { title: (*title).into(), caption: (*caption).into(), pc, ha })
        .collect()
}

fn collect_notifications(
    win: &SettingsWindow,
    rows: &VecModel<NotifyRow>,
    base: &pms_common::NotificationSettings,
) -> pms_common::NotificationSettings {
    let mut n = base.clone();
    n.mqtt_enabled = win.get_mqtt_enabled();
    n.mqtt_host = win.get_mqtt_host().trim().to_string();
    n.mqtt_port = parse_num(&win.get_mqtt_port(), base.mqtt_port);
    n.mqtt_username = win.get_mqtt_user().trim().to_string();
    n.mqtt_password = win.get_mqtt_password().to_string();
    let get = |i: usize| rows.row_data(i).map(|r| (r.pc, r.ha));
    if let Some((pc, ha)) = get(0) {
        (n.plex_pc, n.plex_ha) = (pc, ha);
    }
    if let Some((pc, ha)) = get(1) {
        (n.remote_pc, n.remote_ha) = (pc, ha);
    }
    if let Some((pc, ha)) = get(2) {
        (n.weekly_pc, n.weekly_ha) = (pc, ha);
    }
    if let Some((pc, ha)) = get(3) {
        (n.folders_pc, n.folders_ha) = (pc, ha);
    }
    if let Some((pc, ha)) = get(4) {
        (n.optimise_pc, n.optimise_ha) = (pc, ha);
    }
    if let Some((pc, ha)) = get(5) {
        (n.updates_pc, n.updates_ha) = (pc, ha);
    }
    n
}

/// One line of the service log, ready to filter.
struct LogLine {
    when: String,
    text: String,
    /// 0 info, 1 warning, 2 error, 3 day heading
    tone: i32,
}

/// The export file: service and tray settings together.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ExportFile {
    product: String,
    version: String,
    exported: String,
    service: Settings,
    tray: platform::TraySettings,
}

fn parse_num(text: &str, fallback: i32) -> i32 {
    text.trim().parse::<i32>().unwrap_or(fallback)
}

fn fill(win: &SettingsWindow, aux: &VecModel<AuxEdit>, drives: &VecModel<DriveEdit>, rows: &VecModel<NotifyRow>, s: &Settings) {
    win.set_plex_location(s.user_defined_install_location.clone().into());
    win.set_auto_restart(s.auto_restart);
    win.set_restart_delay(s.restart_delay.to_string().into());
    win.set_health_check(s.health_check_enabled);
    win.set_wait_libraries(s.wait_for_libraries);
    win.set_wait_minutes(s.wait_for_libraries_minutes.to_string().into());
    win.set_plex_auto_update(s.plex_update_auto);
    win.set_wd_enabled(s.watchdog_enabled);
    win.set_wd_slow(s.watchdog_slow_minutes.to_string().into());
    win.set_wd_transcoder(s.watchdog_transcoder_minutes.to_string().into());
    win.set_wd_wait(s.watchdog_wait_for_viewers);
    win.set_app_auto_install(s.app_update_auto);
    win.set_ra_weekly(s.remote_weekly_summary);
    let n = &s.notifications;
    win.set_mqtt_enabled(n.mqtt_enabled);
    win.set_mqtt_host(n.mqtt_host.clone().into());
    win.set_mqtt_port(n.mqtt_port.to_string().into());
    win.set_mqtt_user(n.mqtt_username.clone().into());
    win.set_mqtt_password(n.mqtt_password.clone().into());
    rows.set_vec(notify_rows(n));

    aux.set_vec(
        s.auxiliary_applications
            .iter()
            .map(|a| AuxEdit {
                name: a.name.clone().into(),
                file: a.file_path.clone().into(),
                folder: a.working_folder.clone().into(),
                args: a.argument.clone().into(),
                url: a.url.clone().into(),
                keep_alive: a.keep_alive,
                log_output: a.log_output,
            })
            .collect::<Vec<_>>(),
    );
    drives.set_vec(
        s.drive_maps
            .iter()
            .map(|d| DriveEdit { letter: d.drive_letter.clone().into(), share: d.share_name.clone().into() })
            .collect::<Vec<_>>(),
    );
    win.set_auto_remount(s.auto_remount);
    win.set_remount_count(s.auto_remount_count.to_string().into());
    win.set_remount_delay(s.auto_remount_delay.to_string().into());
    win.set_start_on_mount_fail(s.start_plex_on_mount_fail);

    win.set_ra_monitor(s.remote_access_monitor_enabled);
    win.set_ra_interval(s.remote_access_check_interval_seconds.to_string().into());
    win.set_ra_retry(s.remote_access_retry_enabled);
    win.set_ra_retry_after(s.remote_access_retry_after_minutes.to_string().into());
    win.set_ra_toggle(s.remote_access_restart_enabled);
    win.set_ra_notify(s.remote_access_notify);
    win.set_ra_keep(match s.remote_history_days {
        d if d >= 365 => 2,
        d if d >= 90 => 1,
        _ => 0,
    });
    win.set_ra_merge(s.remote_access_merge_minutes.to_string().into());

    win.set_opt_schedule(s.optimise.schedule_enabled);
    win.set_opt_day(s.optimise.schedule_day);
    win.set_opt_time(s.optimise.schedule_time.clone().into());
    win.set_opt_monthly(s.optimise.monthly_deep_clean);
    win.set_opt_photo_sched(s.optimise.clear_photo_cache);
    win.set_opt_keep(s.optimise.backups_to_keep.to_string().into());
    win.set_opt_backup(s.optimise.backup_enabled);
    win.set_opt_backup_folder(s.optimise.backup_folder.clone().into());
}

fn collect(
    win: &SettingsWindow,
    aux: &VecModel<AuxEdit>,
    drives: &VecModel<DriveEdit>,
    rows: &VecModel<NotifyRow>,
    base: &Settings,
) -> Settings {
    let mut s = base.clone();
    s.user_defined_install_location = win.get_plex_location().trim().to_string();
    s.auto_restart = win.get_auto_restart();
    s.restart_delay = parse_num(&win.get_restart_delay(), base.restart_delay);
    s.health_check_enabled = win.get_health_check();
    s.wait_for_libraries = win.get_wait_libraries();
    s.wait_for_libraries_minutes = parse_num(&win.get_wait_minutes(), base.wait_for_libraries_minutes);
    s.plex_update_auto = win.get_plex_auto_update();
    s.watchdog_enabled = win.get_wd_enabled();
    s.watchdog_slow_minutes = parse_num(&win.get_wd_slow(), base.watchdog_slow_minutes);
    s.watchdog_transcoder_minutes = parse_num(&win.get_wd_transcoder(), base.watchdog_transcoder_minutes);
    s.watchdog_wait_for_viewers = win.get_wd_wait();
    s.app_update_auto = win.get_app_auto_install();
    s.remote_weekly_summary = win.get_ra_weekly();
    s.notifications = collect_notifications(win, rows, &base.notifications);

    s.auxiliary_applications = aux
        .iter()
        .map(|a| AuxiliaryApplication {
            name: a.name.trim().to_string(),
            file_path: a.file.trim().to_string(),
            working_folder: a.folder.trim().to_string(),
            argument: a.args.to_string(),
            keep_alive: a.keep_alive,
            log_output: a.log_output,
            url: a.url.trim().to_string(),
        })
        .collect();
    s.drive_maps = drives
        .iter()
        .map(|d| DriveMap { share_name: d.share.trim().to_string(), drive_letter: d.letter.trim().to_string() })
        .collect();
    s.auto_remount = win.get_auto_remount();
    s.auto_remount_count = parse_num(&win.get_remount_count(), base.auto_remount_count);
    s.auto_remount_delay = parse_num(&win.get_remount_delay(), base.auto_remount_delay);
    s.start_plex_on_mount_fail = win.get_start_on_mount_fail();

    s.remote_access_monitor_enabled = win.get_ra_monitor();
    s.remote_access_check_interval_seconds =
        parse_num(&win.get_ra_interval(), base.remote_access_check_interval_seconds);
    s.remote_access_retry_enabled = win.get_ra_retry();
    s.remote_access_retry_after_minutes =
        parse_num(&win.get_ra_retry_after(), base.remote_access_retry_after_minutes);
    s.remote_access_restart_enabled = win.get_ra_toggle();
    s.remote_access_notify = win.get_ra_notify();
    s.remote_history_days = match win.get_ra_keep() {
        2 => 365,
        1 => 90,
        _ => 31,
    };
    s.remote_access_merge_minutes = parse_num(&win.get_ra_merge(), base.remote_access_merge_minutes);

    s.optimise.schedule_enabled = win.get_opt_schedule();
    s.optimise.schedule_day = win.get_opt_day();
    s.optimise.schedule_time = win.get_opt_time().trim().to_string();
    s.optimise.monthly_deep_clean = win.get_opt_monthly();
    s.optimise.clear_photo_cache = win.get_opt_photo_sched();
    s.optimise.backups_to_keep = parse_num(&win.get_opt_keep(), base.optimise.backups_to_keep);
    s.optimise.backup_enabled = win.get_opt_backup();
    s.optimise.backup_folder = win.get_opt_backup_folder().trim().to_string();
    s.sanitised()
}

/// Ask for everything the window shows.
fn request_data(app: &App) {
    background(&app.tx, || {
        Some(Msg::Settings(ipc::get_settings().map_err(|e| e.to_string())))
    });
    request_optimise(app);
    background(&app.tx, || match ipc::call(&Request::GetPlexOutages { days: 30 }) {
        Ok(Response::PlexOutages { outages }) => Some(Msg::PlexOutages(outages)),
        _ => None,
    });
    crate::history::request_full(app);
}

fn request_optimise(app: &App) {
    background(&app.tx, || match ipc::call(&Request::GetOptimiseInfo) {
        Ok(Response::OptimiseInfo { info }) => Some(Msg::Optimise(info)),
        _ => None,
    });
}

pub fn open(app: &Rc<RefCell<App>>) {
    if let Some(s) = &app.borrow().settings {
        let _ = s.win.show();
        platform::bring_to_front(platform::find_window(SETTINGS_TITLE));
        return;
    }
    let win = match SettingsWindow::new() {
        Ok(w) => w,
        Err(e) => {
            log::error!("Couldn't open settings: {e}");
            return;
        }
    };
    let aux = Rc::new(VecModel::<AuxEdit>::default());
    let drives = Rc::new(VecModel::<DriveEdit>::default());
    let notify_rows_model = Rc::new(VecModel::<NotifyRow>::from(notify_rows(&pms_common::NotificationSettings::default())));
    win.set_aux_apps(ModelRc::from(aux.clone()));
    win.set_drives(ModelRc::from(drives.clone()));
    win.set_notify_rows(ModelRc::from(notify_rows_model.clone()));

    {
        let a = app.borrow();
        win.global::<Theme>().set_dark(a.tray_settings.dark());
        win.set_theme_mode(a.tray_settings.theme);
        win.set_notify(a.tray_settings.notify);
        win.set_start_at_signin(platform::start_at_signin());
        win.set_service_version(format!("Service {}", pms_common::VERSION).into());
        win.set_app_auto_check(a.tray_settings.check_app_updates);
        win.set_banner("Loading settings…".into());
        win.set_busy(true);
    }

    wire(app, &win, &aux, &drives);

    let weak = Rc::downgrade(app);
    win.window().on_close_requested(move || {
        if let Some(a) = weak.upgrade() {
            if let Ok(mut a) = a.try_borrow_mut() {
                a.settings_close = true;
            }
        }
        slint::CloseRequestResponse::HideWindow
    });

    // Open where it was last time (if that's still on a screen).
    let place = app.borrow().tray_settings.settings_window.filter(|p| p.on_screen());
    if let Some(p) = place {
        win.window().set_size(slint::PhysicalSize::new(p.width, p.height));
        win.window().set_position(slint::PhysicalPosition::new(p.x, p.y));
        win.set_page(p.page.clamp(0, 7));
    }
    let _ = win.show();
    if let Some(p) = place {
        // Size and place again: some systems apply them only once the window exists.
        win.window().set_position(slint::PhysicalPosition::new(p.x, p.y));
        if p.maximised {
            win.window().set_maximized(true);
            win.set_maximised(true);
        }
    }

    {
        let mut a = app.borrow_mut();
        a.settings = Some(SettingsCtx {
            win,
            aux,
            drives,
            loaded: None,
            last_optimise_fetch: Instant::now(),
            last_task: String::new(),
            log_lines: Vec::new(),
            update_check_asked: None,
            groups: Vec::new(),
            day_texts: Vec::new(),
            notify_rows: notify_rows_model,
            backups: Vec::new(),
            plex_version: String::new(),
            restore_name: String::new(),
        });
    }
    show_app_update(&app.borrow());
    // Look on GitHub when Settings opens, if that hasn't been done since the tray started.
    {
        let mut a = app.borrow_mut();
        if a.tray_settings.check_app_updates && a.app_update.checked_at.is_none() && !a.app_update.checking {
            a.check_app_update(true);
        }
    }
    let a = app.borrow();
    request_data(&a);
    if a.settings.as_ref().map(|c| c.win.get_page() == 7).unwrap_or(false) {
        request_log(&a);
    }
    refresh_status(&a);
}

fn request_log(app: &App) {
    background(&app.tx, || {
        Some(Msg::Log(ipc::get_text(&Request::GetLog { lines: 5000 }).map_err(|e| e.to_string())))
    });
}

/// Recent drops, summary, chart and advice. Only rebuilt when the history changes, so the
/// list keeps its scroll position.
pub fn refresh_drops(app: &mut App) {
    let merge = app.merge_minutes;
    let groups = views::group_drops(&app.history_full, merge);
    let summary = views::remote_summary_view(&groups, &app.history_full, app.status.as_ref());
    let Some(ctx) = app.settings.as_mut() else { return };
    let w = &ctx.win;
    // Newest first; the key is the group's index.
    let rows: Vec<crate::DropRow> = groups.iter().enumerate().rev().map(|(i, g)| views::drop_row(g, i as i32)).collect();
    w.set_ra_drop_count(groups.len() as i32);
    w.set_ra_drops_note(views::drops_note(&groups).into());
    let weekly = pms_common::summary::weekly_summary(&app.history_full, chrono::Utc::now());
    w.set_ra_weekly_title(weekly.title.into());
    w.set_ra_weekly_body(weekly.body.into());
    w.set_ra_drops(ModelRc::new(VecModel::from(rows)));
    w.set_ra_stats(ModelRc::new(VecModel::from(summary.stats)));
    w.set_ra_days(ModelRc::new(VecModel::from(summary.days)));
    w.set_ra_chart_range(summary.range.into());
    w.set_ra_advice(summary.advice.into());
    let picked = w.get_ra_day_picked();
    if picked >= 0 {
        if let Some(t) = summary.day_texts.get(picked as usize) {
            w.set_ra_day_text(t.clone().into());
        }
    }
    ctx.day_texts = summary.day_texts;
    ctx.groups = groups;
}

/// Remember where the window is, for next time.
pub fn remember_place(app: &mut App, ctx: &SettingsCtx) {
    let window = ctx.win.window();
    let maximised = window.is_maximized();
    let mut place = app.tray_settings.settings_window.unwrap_or_default();
    // A minimised window reports a far-off position; on_screen() ignores that next time.
    if !maximised {
        let pos = window.position();
        let size = window.size();
        place.x = pos.x;
        place.y = pos.y;
        place.width = size.width;
        place.height = size.height;
    }
    place.maximised = maximised;
    place.page = ctx.win.get_page();
    app.tray_settings.settings_window = Some(place);
    app.tray_settings.save();
}

fn parse_log(text: &str) -> Vec<LogLine> {
    let mut out = Vec::new();
    let mut day = String::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix("── ") {
            let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
            if let Ok(date) = chrono::NaiveDate::parse_from_str(&digits, "%Y%m%d") {
                day = date.format("%a %d %b").to_string();
                out.push(LogLine { when: String::new(), text: date.format("%A %-d %B %Y").to_string(), tone: 3 });
            }
            continue;
        }
        // "[08:15:02 INF] message"
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                let head = &line[1..end];
                let mut parts = head.split_whitespace();
                let time = parts.next().unwrap_or("");
                let level = parts.next().unwrap_or("");
                let tone = match level {
                    "ERR" | "FTL" => 2,
                    "WRN" => 1,
                    _ => 0,
                };
                out.push(LogLine {
                    when: format!("{day} {time}").trim().to_string(),
                    text: line[end + 1..].trim().to_string(),
                    tone,
                });
                continue;
            }
        }
        out.push(LogLine { when: String::new(), text: line.to_string(), tone: 0 });
    }
    out
}

const OUTAGE_WORDS: [&str; 9] = [
    "Plex is down",
    "Plex is back up",
    "Plex has stopped answering",
    "Remote access dropped",
    "Remote access is back",
    "internet connection is down",
    "was updated from",
    "Starting Plex anyway",
    "Waiting for library folders",
];

/// Show the log lines that match the filter and search, newest day first.
fn apply_log_filter(ctx: &SettingsCtx) {
    let filter = ctx.win.get_log_filter();
    let search = ctx.win.get_log_search().to_lowercase();
    let keep = |l: &LogLine| -> bool {
        let by_filter = match filter {
            1 => l.tone == 1 || l.tone == 2,
            2 => OUTAGE_WORDS.iter().any(|w| l.text.contains(w)),
            _ => true,
        };
        by_filter && (search.is_empty() || l.text.to_lowercase().contains(&search))
    };
    // Group by day (heading + lines), newest day first and newest line first.
    let mut days: Vec<(Option<&LogLine>, Vec<&LogLine>)> = vec![(None, Vec::new())];
    for l in &ctx.log_lines {
        if l.tone == 3 {
            days.push((Some(l), Vec::new()));
        } else if keep(l) {
            if let Some(last) = days.last_mut() {
                last.1.push(l);
            }
        }
    }
    let mut rows: Vec<LogRow> = Vec::new();
    let mut shown = 0;
    for (heading, lines) in days.iter().rev() {
        if lines.is_empty() {
            continue;
        }
        if let Some(h) = heading {
            rows.push(LogRow { when: SharedString::default(), text: h.text.clone().into(), tone: 3 });
        }
        for l in lines.iter().rev() {
            rows.push(LogRow { when: l.when.clone().into(), text: l.text.clone().into(), tone: l.tone });
            shown += 1;
        }
    }
    let total = ctx.log_lines.iter().filter(|l| l.tone != 3).count();
    ctx.win.set_log_count(
        if shown == total {
            format!("{total} lines, newest first")
        } else {
            format!("{shown} of {total} lines, newest first")
        }
        .into(),
    );
    ctx.win.set_log_rows(ModelRc::new(VecModel::from(rows)));
}

fn wire(app: &Rc<RefCell<App>>, win: &SettingsWindow, aux: &Rc<VecModel<AuxEdit>>, drives: &Rc<VecModel<DriveEdit>>) {
    // ---- own title bar
    win.on_start_drag(|| platform::start_window_drag(platform::find_window(SETTINGS_TITLE)));
    win.on_start_resize(|| platform::start_window_resize(platform::find_window(SETTINGS_TITLE)));
    let w = win.as_weak();
    win.on_minimise(move || {
        if let Some(w) = w.upgrade() {
            w.window().set_minimized(true);
        }
    });
    let w = win.as_weak();
    win.on_toggle_maximise(move || {
        if let Some(w) = w.upgrade() {
            let max = !w.window().is_maximized();
            w.window().set_maximized(max);
            w.set_maximised(max);
        }
    });
    let a = Rc::downgrade(app);
    win.on_close_window(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().settings_close = true;
        }
    });

    // ---- Plex updates
    let a = Rc::downgrade(app);
    win.on_plex_check_update(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().send(Request::CheckPlexUpdate);
            let mut a = a.borrow_mut();
            if let Some(s) = a.settings.as_mut() {
                s.update_check_asked = Some(chrono::Utc::now());
                s.win.set_plex_checking(true);
                s.win.set_banner("Looking for a Plex update…".into());
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_plex_install_update(move || {
        if let Some(a) = a.upgrade() {
            crate::install_update(&a);
        }
    });

    // ---- this app's own updates (GitHub)
    let a = Rc::downgrade(app);
    win.on_app_check_update(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().check_app_update(true);
        }
    });
    let a = Rc::downgrade(app);
    win.on_app_install_update(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().install_app_update();
        }
    });
    let a = Rc::downgrade(app);
    win.on_app_open_release(move || {
        if let Some(a) = a.upgrade() {
            let page = a
                .borrow()
                .app_update
                .newer
                .as_ref()
                .map(|r| r.page.clone())
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| format!("https://github.com/{}/releases", crate::app_update::REPO));
            pms_common::win::shell_open(&page);
        }
    });

    // ---- log
    let a = Rc::downgrade(app);
    win.on_log_refresh(move || {
        if let Some(a) = a.upgrade() {
            request_log(&a.borrow());
        }
    });
    let a = Rc::downgrade(app);
    win.on_log_open(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().view_log();
        }
    });
    let a = Rc::downgrade(app);
    win.on_log_filter_changed(move |_| {
        if let Some(a) = a.upgrade() {
            if let Some(ctx) = &a.borrow().settings {
                apply_log_filter(ctx);
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_log_search_changed(move |_| {
        if let Some(a) = a.upgrade() {
            if let Some(ctx) = &a.borrow().settings {
                apply_log_filter(ctx);
            }
        }
    });

    // ---- export / import
    let a = Rc::downgrade(app);
    win.on_export_settings(move || export_settings(&a));
    let a = Rc::downgrade(app);
    win.on_import_settings(move || import_settings(&a));

    // ---- footer
    let a = Rc::downgrade(app);
    win.on_save(move || save(&a));
    let a = Rc::downgrade(app);
    win.on_cancel(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().settings_close = true;
        }
    });

    // ---- general
    let w = win.as_weak();
    win.on_browse_plex(move || {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Find Plex Media Server.exe")
            .add_filter("Plex Media Server", &["exe"])
            .pick_file()
        {
            if let Some(w) = w.upgrade() {
                w.set_plex_location(path.to_string_lossy().to_string().into());
            }
        }
    });

    // ---- auxiliary apps
    let m = aux.clone();
    let w = win.as_weak();
    win.on_aux_add(move || {
        m.push(AuxEdit {
            name: "New app".into(),
            file: SharedString::default(),
            folder: SharedString::default(),
            args: SharedString::default(),
            url: SharedString::default(),
            keep_alive: true,
            log_output: true,
        });
        if let Some(w) = w.upgrade() {
            w.set_aux_selected(m.row_count() as i32 - 1);
        }
    });
    let m = aux.clone();
    let w = win.as_weak();
    win.on_aux_remove(move |i| {
        if (i as usize) < m.row_count() {
            m.remove(i as usize);
        }
        if let Some(w) = w.upgrade() {
            w.set_aux_selected(-1);
        }
    });
    let m = aux.clone();
    win.on_aux_set_text(move |i, field, value| {
        let Some(mut row) = m.row_data(i as usize) else { return };
        match field.as_str() {
            "name" => row.name = value,
            "file" => row.file = value,
            "folder" => row.folder = value,
            "args" => row.args = value,
            "url" => row.url = value,
            _ => return,
        }
        m.set_row_data(i as usize, row);
    });
    let m = aux.clone();
    win.on_aux_set_bool(move |i, field, value| {
        let Some(mut row) = m.row_data(i as usize) else { return };
        match field.as_str() {
            "keep-alive" => row.keep_alive = value,
            "log-output" => row.log_output = value,
            _ => return,
        }
        m.set_row_data(i as usize, row);
    });
    let m = aux.clone();
    win.on_aux_browse_file(move |i| {
        let Some(mut row) = m.row_data(i as usize) else { return };
        if let Some(path) = rfd::FileDialog::new().set_title("Choose the program").add_filter("Programs", &["exe", "bat", "cmd"]).pick_file() {
            if row.name.is_empty() || row.name == "New app" {
                if let Some(stem) = path.file_stem() {
                    row.name = stem.to_string_lossy().to_string().into();
                }
            }
            if row.folder.is_empty() {
                if let Some(dir) = path.parent() {
                    row.folder = dir.to_string_lossy().to_string().into();
                }
            }
            row.file = path.to_string_lossy().to_string().into();
            m.set_row_data(i as usize, row);
        }
    });
    let m = aux.clone();
    win.on_aux_browse_folder(move |i| {
        let Some(mut row) = m.row_data(i as usize) else { return };
        if let Some(path) = rfd::FileDialog::new().set_title("Choose the folder to start in").pick_folder() {
            row.folder = path.to_string_lossy().to_string().into();
            m.set_row_data(i as usize, row);
        }
    });

    // ---- drives
    let m = drives.clone();
    win.on_drive_add(move || {
        m.push(DriveEdit { letter: SharedString::default(), share: SharedString::default() });
    });
    let m = drives.clone();
    win.on_drive_remove(move |i| {
        if (i as usize) < m.row_count() {
            m.remove(i as usize);
        }
    });
    let m = drives.clone();
    win.on_drive_set(move |i, letter, share| {
        if (i as usize) < m.row_count() {
            m.set_row_data(i as usize, DriveEdit { letter, share });
        }
    });

    // ---- remote access
    let a = Rc::downgrade(app);
    win.on_ra_check(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().send(Request::CheckRemoteAccess);
        }
    });
    let a = Rc::downgrade(app);
    win.on_ra_retry_now(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().send(Request::RetryRemoteAccess);
        }
    });

    let a = Rc::downgrade(app);
    win.on_ra_open_drop(move |key| {
        if let Some(a) = a.upgrade() {
            let start = a
                .borrow()
                .settings
                .as_ref()
                .and_then(|c| c.groups.get(key.max(0) as usize).map(|g| g.start));
            crate::history::open(&a, start, Some(3));
        }
    });
    let a = Rc::downgrade(app);
    win.on_ra_view_all(move || {
        if let Some(a) = a.upgrade() {
            crate::history::open(&a, None, None);
        }
    });
    let a = Rc::downgrade(app);
    win.on_ra_timeline_clicked(move |hours, fraction| {
        if let Some(a) = a.upgrade() {
            let hours = hours.max(1) as i64;
            let at = chrono::Utc::now() - chrono::Duration::hours(hours)
                + chrono::Duration::seconds((fraction.clamp(0.0, 1.0) as f64 * hours as f64 * 3600.0) as i64);
            crate::history::open(&a, Some(at), Some(if hours <= 24 { 0 } else { 1 }));
        }
    });
    let a = Rc::downgrade(app);
    win.on_ra_day_chosen(move |i| {
        if let Some(a) = a.upgrade() {
            if let Some(ctx) = &a.borrow().settings {
                if let Some(t) = ctx.day_texts.get(i.max(0) as usize) {
                    ctx.win.set_ra_day_text(t.clone().into());
                }
            };
        }
    });
    let a = Rc::downgrade(app);
    win.on_ra_clear_history(move || {
        if !platform::confirm(
            "Clear remote access history",
            "Forget every remote access drop that has ended? The summary, chart and lists start again from now.",
        ) {
            return;
        }
        if let Some(a) = a.upgrade() {
            let a = a.borrow();
            let tx = a.tx.clone();
            background(&tx, || {
                let _ = ipc::call(&Request::ClearRemoteHistory);
                match ipc::call(&Request::GetRemoteHistory { days: 365 }) {
                    Ok(Response::RemoteHistory { outages }) => Some(Msg::RemoteHistoryFull(outages)),
                    Err(e) => Some(Msg::Error(e.to_string())),
                    _ => None,
                }
            });
        }
    });

    // ---- optimise
    let a = Rc::downgrade(app);
    win.on_opt_run(move |task| {
        let task = match task.as_str() {
            "Quick" => OptimiseTask::Quick,
            "DeepClean" => OptimiseTask::DeepClean,
            "EmptyTrash" => OptimiseTask::EmptyTrash,
            "CleanBundles" => OptimiseTask::CleanBundles,
            "ClearPhotoCache" => OptimiseTask::ClearPhotoCache,
            "ClearTranscodeTemp" => OptimiseTask::ClearTranscodeTemp,
            _ => return,
        };
        if task == OptimiseTask::DeepClean
            && !platform::confirm(
                "Deep clean",
                "Plex will be stopped for a few minutes while its database is backed up, checked, compacted \
                 and re-indexed. If someone is watching, it waits for them to finish first.\n\nRun a deep clean now?",
            )
        {
            return;
        }
        if let Some(a) = a.upgrade() {
            let a = a.borrow();
            a.send(Request::RunOptimise { task });
            if let Some(s) = &a.settings {
                s.win.set_opt_task(format!("{}: starting…", task.describe()).into());
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_opt_restore(move |name| {
        if let Some(a) = a.upgrade() {
            if let Some(ctx) = a.borrow_mut().settings.as_mut() {
                show_restore_preview(ctx, name.as_str());
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_restore_confirm(move || {
        if let Some(a) = a.upgrade() {
            let name = a.borrow().settings.as_ref().map(|c| c.restore_name.clone()).unwrap_or_default();
            if !name.is_empty() {
                a.borrow().send(Request::RestoreBackup { name });
            }
        }
    });

    let w = win.as_weak();
    win.on_opt_browse_backup(move || {
        if let Some(dir) = rfd::FileDialog::new().set_title("Where to keep database backups").pick_folder() {
            if let Some(w) = w.upgrade() {
                w.set_opt_backup_folder(dir.to_string_lossy().to_string().into());
            }
        }
    });
    let w = win.as_weak();
    win.on_opt_open_backups(move || {
        if let Some(w) = w.upgrade() {
            let chosen = w.get_opt_backup_folder().trim().to_string();
            let folder = if chosen.is_empty() { w.get_opt_backup_default().to_string() } else { chosen };
            if folder.is_empty() {
                return;
            }
            let _ = std::fs::create_dir_all(&folder);
            if !pms_common::win::shell_open(&folder) {
                platform::alert(
                    "Backups",
                    &format!("Couldn't open {folder}. It may belong to the service's account; open it as an administrator."),
                );
            }
        }
    });

    // ---- help and notifications
    let a = Rc::downgrade(app);
    win.on_copy_diagnostics(move || {
        if let Some(a) = a.upgrade() {
            let a = a.borrow();
            if let Some(ctx) = &a.settings {
                ctx.win.set_banner("Gathering diagnostics…".into());
            }
            background(&a.tx, || Some(Msg::Diagnostics(diagnostics())));
        }
    });
    let w = win.as_weak();
    win.on_mqtt_copy_automation(move || {
        if let Some(w) = w.upgrade() {
            w.set_banner(
                if platform::copy_text(EXAMPLE_AUTOMATION) {
                    "Example automation copied. In Home Assistant: Settings › Automations › Create › Edit in YAML, paste it, and change notify.mobile_app_YOUR_PHONE to your phone."
                } else {
                    "Couldn't use the clipboard. Try again."
                }
                .into(),
            );
        }
    });
    let a = Rc::downgrade(app);
    win.on_mqtt_test(move || {
        if let Some(a) = a.upgrade() {
            let a = a.borrow();
            let Some(ctx) = &a.settings else { return };
            let base = ctx.loaded.as_ref().map(|s| s.notifications.clone()).unwrap_or_default();
            let mut notifications = collect_notifications(&ctx.win, &ctx.notify_rows, &base);
            notifications.mqtt_enabled = true;
            ctx.win.set_mqtt_testing(true);
            background(&a.tx, move || {
                Some(Msg::NotifyTest(
                    ipc::get_text(&Request::TestNotifications { notifications }).map_err(|e| e.to_string()),
                ))
            });
        }
    });

    // ---- pages and theme
    let a = Rc::downgrade(app);
    win.on_page_changed(move |page| {
        if let Some(a) = a.upgrade() {
            let a = a.borrow();
            if page == 4 {
                request_optimise(&a);
            }
            if page == 7 {
                request_log(&a);
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_theme_changed(move |mode| {
        if let Some(a) = a.upgrade() {
            let dark = match mode {
                1 => false,
                2 => true,
                _ => platform::system_dark(),
            };
            a.borrow().apply_theme(dark);
        }
    });
}

fn save(app: &Weak<RefCell<App>>) {
    let Some(app) = app.upgrade() else { return };
    let (win, tray, signin, new_settings) = {
        let a = app.borrow();
        let Some(ctx) = &a.settings else { return };
        let tray = platform::TraySettings {
            theme: ctx.win.get_theme_mode(),
            notify: ctx.win.get_notify(),
            settings_window: a.tray_settings.settings_window,
            check_app_updates: ctx.win.get_app_auto_check(),
            last_app_update_check: a.tray_settings.last_app_update_check,
            app_update_announced: a.tray_settings.app_update_announced.clone(),
        };
        let can_manage = a.status.as_ref().map(|s| s.can_manage).unwrap_or(false);
        // Only send the service settings when something changed and this user may change them.
        let new_settings = match &ctx.loaded {
            Some(base) if can_manage => {
                let updated = collect(&ctx.win, &ctx.aux, &ctx.drives, &ctx.notify_rows, base);
                (updated != *base).then_some(updated)
            }
            _ => None,
        };
        (ctx.win.clone_strong(), tray, ctx.win.get_start_at_signin(), new_settings)
    };

    // Tray settings belong to this Windows account: always saved.
    tray.save();
    if signin != platform::start_at_signin() {
        platform::set_start_at_signin(signin);
    }
    let mut a = app.borrow_mut();
    a.tray_settings = tray;

    if let Some(n) = &new_settings {
        a.merge_minutes = n.remote_access_merge_minutes as i64;
    }
    match new_settings {
        Some(settings) => {
            win.set_busy(true);
            win.set_banner("Saving…".into());
            let wake = a.wake.clone();
            background(&a.tx, move || {
                let r = ipc::call_ok(&Request::SetSettings { settings }).map_err(|e| e.to_string());
                let _ = wake.send(());
                Some(Msg::Saved(r))
            });
        }
        None => a.settings_close = true,
    }
}

/// Results for the settings window.
pub fn handle(app: &mut App, msg: Msg) {
    // The merge setting may have changed what Recent drops shows.
    let reload_drops = matches!(&msg, Msg::Settings(Ok(_)));
    match msg {
        Msg::Settings(result) => {
            let Some(ctx) = app.settings.as_mut() else { return };
            match result {
                Ok(s) => {
                    fill(&ctx.win, &ctx.aux, &ctx.drives, &ctx.notify_rows, &s);
                    app.merge_minutes = s.remote_access_merge_minutes as i64;
                    ctx.loaded = Some(s);
                    ctx.win.set_banner(SharedString::default());
                    ctx.win.set_busy(false);
                }
                Err(e) => {
                    ctx.win.set_banner(format!("Couldn't load the settings: {e}").into());
                    ctx.win.set_busy(false);
                }
            }
        }
        Msg::Optimise(info) => {
            let Some(ctx) = app.settings.as_mut() else { return };
            let v = views::optimise_view(&info);
            let w = &ctx.win;
            w.set_opt_size(v.size);
            w.set_opt_free(v.free);
            w.set_opt_free_note(v.free_note);
            w.set_opt_free_high(v.free_high);
            w.set_opt_last_deep(v.last_deep);
            w.set_opt_photo(v.photo);
            w.set_opt_transcode(v.transcode);
            w.set_opt_task(v.task);
            w.set_opt_sqlite(v.sqlite);
            w.set_opt_runs(v.runs);
            w.set_opt_backups(v.backups);
            w.set_opt_backup_default(info.default_backup_dir.clone().into());
            let health = views::health_view(&info);
            w.set_opt_health_tiles(ModelRc::new(VecModel::from(health.tiles)));
            w.set_opt_health_bars(ModelRc::new(VecModel::from(health.bars)));
            w.set_opt_health_line(health.line.into());
            w.set_opt_health_note(health.note.into());
            ctx.backups = info.backups.clone();
            ctx.plex_version = info.plex_version.clone();
            // Show how the latest run went, for a while after it finished.
            let latest = info.history.first().filter(|r| (chrono::Utc::now() - r.finished).num_minutes() < 30);
            match (info.task.is_none(), latest) {
                (true, Some(run)) => {
                    w.set_opt_result(
                        format!(
                            "Finished at {} · {}",
                            run.finished.with_timezone(&chrono::Local).format("%H:%M"),
                            run.summary
                        )
                        .into(),
                    );
                    w.set_opt_result_tone(if run.ok { 0 } else { 2 });
                }
                _ => w.set_opt_result(SharedString::default()),
            }
            ctx.last_optimise_fetch = Instant::now();
        }
        Msg::Log(result) => {
            let Some(ctx) = app.settings.as_mut() else { return };
            match result {
                Ok(text) => {
                    ctx.log_lines = parse_log(&text);
                    apply_log_filter(ctx);
                }
                Err(e) => ctx.win.set_log_count(format!("Couldn't read the log: {e}").into()),
            }
        }
        Msg::NotifyTest(result) => {
            if let Some(ctx) = app.settings.as_ref() {
                ctx.win.set_mqtt_testing(false);
                ctx.win.set_banner(
                    match result {
                        Ok(text) => text,
                        Err(e) => format!("Home Assistant test: {e}"),
                    }
                    .into(),
                );
            }
        }
        Msg::Diagnostics(text) => {
            if let Some(ctx) = app.settings.as_ref() {
                let lines = text.lines().count();
                ctx.win.set_banner(
                    if platform::copy_text(&text) {
                        format!("Diagnostics copied ({lines} lines), with passwords and IP addresses removed.")
                    } else {
                        "Couldn't use the clipboard. Try again.".to_string()
                    }
                    .into(),
                );
            }
        }
        Msg::PlexOutages(list) => {
            if let Some(ctx) = app.settings.as_ref() {
                ctx.win.set_plex_outages(views::plex_outage_rows(&list));
            }
        }
        Msg::Saved(result) => {
            if let Some(ctx) = app.settings.as_ref() {
                ctx.win.set_busy(false);
                match result {
                    Ok(()) => app.settings_close = true,
                    Err(e) => ctx.win.set_banner(format!("Not saved: {e}").into()),
                }
            }
            if app.settings_close {
                app.apply_theme(app.tray_settings.dark());
            }
        }
        _ => {}
    }
    if reload_drops {
        refresh_drops(app);
    }
}

/// Live status for the open settings window.
pub fn refresh_status(app: &App) {
    let Some(ctx) = app.settings.as_ref() else { return };
    let w = &ctx.win;
    let st = app.status.as_ref();
    w.set_can_manage(st.map(|s| s.can_manage).unwrap_or(false));
    w.set_plex_running(st.map(|s| s.plex == PlexState::Running).unwrap_or(false));
    w.set_plex_status(match st {
        None => "Service not reachable".into(),
        Some(s) => format!("Plex is {}", s.plex.describe().to_lowercase().trim_end_matches('…')).into(),
    });

    if let Some(s) = st {
        w.set_plex_update(s.plex_update.clone().unwrap_or_default().into());
        w.set_plex_version_text(
            if s.plex_version.is_empty() {
                "Plex Media Server version not known yet".to_string()
            } else {
                format!("Running Plex Media Server {}", s.plex_version)
            }
            .into(),
        );
        let checked = s
            .plex_update_checked
            .map(|t| format!(" · checked {}", t.with_timezone(&chrono::Local).format("%a %H:%M")))
            .unwrap_or_default();
        w.set_plex_update_note(format!("{}{checked}", s.plex_update_note).into());
        // "Check now" answered: say what it found.
        if let (Some(asked), Some(done)) = (ctx.update_check_asked, s.plex_update_checked) {
            if done >= asked {
                w.set_plex_checking(false);
                w.set_banner(s.plex_update_note.clone().into());
            }
        }
        w.set_mqtt_status(s.mqtt_status.clone().into());
        w.set_mqtt_tone(match s.mqtt_ok {
            Some(true) => 0,
            Some(false) => 2,
            None => 3,
        });
        let r = &s.remote;
        w.set_ra_state(r.state.describe().into());
        w.set_ra_tone(views::remote_tone(r.state));
        let mut detail = Vec::new();
        if !r.public_address.is_empty() && r.state == RemoteState::Reachable {
            detail.push(format!("Public address {}", r.public_address));
        }
        if let Some(t) = r.last_checked {
            detail.push(format!(
                "checked {}",
                t.with_timezone(&chrono::Local).format("%H:%M")
            ));
        }
        if !r.message.is_empty() && r.state != RemoteState::Reachable {
            detail.push(format!("Plex says: {}", r.message));
        }
        w.set_ra_detail(detail.join(" · ").into());
        let next = match (r.next_action.is_empty(), r.next_action_at) {
            (false, Some(at)) => format!(
                "Next: {} at {}",
                r.next_action.to_lowercase(),
                at.with_timezone(&chrono::Local).format("%H:%M")
            ),
            (false, None) => r.next_action.clone(),
            _ => String::new(),
        };
        w.set_ra_next(next.into());
        let (day, _, _) = views::segments(&app.history, 24);
        let (week, _, _) = views::segments(&app.history, 24 * 7);
        w.set_ra_day(views::segments_model(day));
        w.set_ra_week(views::segments_model(week));
        w.set_ra_empty(matches!(r.state, RemoteState::PlexNotRunning | RemoteState::NotMonitoring | RemoteState::NotSignedIn));
        w.set_ra_summary(views::remote_summary(s, &app.history).into());
        w.set_ra_port(r.port_mapping.clone().into());
        w.set_ra_busy(r.busy);
        w.set_ra_retry_allowed(r.retry_available_at.map(|t| t <= chrono::Utc::now()).unwrap_or(true));

        // Keep the Optimise page current while something runs.
        let task = s.task.clone().unwrap_or_default();
        let page = w.get_page();
        if task != ctx.last_task {
            if !task.is_empty() {
                w.set_opt_task(task.clone().into());
            }
            if page == 4 {
                request_optimise(app);
            }
        } else if page == 4 && !task.is_empty() && ctx.last_optimise_fetch.elapsed() > Duration::from_secs(10) {
            request_optimise(app);
        }
    }
}

/// Remember the task shown, so the next change triggers a refresh. Called after refresh_status.
pub fn note_task(app: &mut App) {
    // Stop waiting for an update check once its answer has been shown.
    let checked = app.status.as_ref().and_then(|s| s.plex_update_checked);
    if let Some(ctx) = app.settings.as_mut() {
        if let (Some(asked), Some(done)) = (ctx.update_check_asked, checked) {
            if done >= asked {
                ctx.update_check_asked = None;
            }
        }
    }

    let task = app.status.as_ref().and_then(|s| s.task.clone()).unwrap_or_default();
    if let Some(ctx) = app.settings.as_mut() {
        if ctx.last_task != task {
            ctx.last_task = task;
            ctx.last_optimise_fetch = Instant::now();
        }
    }
}

fn export_settings(app: &Weak<RefCell<App>>) {
    let Some(app) = app.upgrade() else { return };
    let file = {
        let a = app.borrow();
        let Some(ctx) = &a.settings else { return };
        let Some(base) = &ctx.loaded else {
            ctx.win.set_banner("The settings haven't loaded yet.".into());
            return;
        };
        ExportFile {
            product: "Plex Media Server Service".into(),
            version: pms_common::VERSION.into(),
            exported: chrono::Local::now().to_rfc3339(),
            service: collect(&ctx.win, &ctx.aux, &ctx.drives, &ctx.notify_rows, base),
            tray: platform::TraySettings {
                theme: ctx.win.get_theme_mode(),
                notify: ctx.win.get_notify(),
                check_app_updates: ctx.win.get_app_auto_check(),
                ..Default::default()
            },
        }
    };
    let name = format!("Plex Media Server Service settings {}.json", chrono::Local::now().format("%Y-%m-%d"));
    let Some(path) = rfd::FileDialog::new()
        .set_title("Export settings")
        .set_file_name(name.as_str())
        .add_filter("Settings", &["json"])
        .save_file()
    else {
        return;
    };
    let result = serde_json::to_string_pretty(&file)
        .map_err(|e| e.to_string())
        .and_then(|text| std::fs::write(&path, text).map_err(|e| e.to_string()));
    let a = app.borrow();
    if let Some(ctx) = &a.settings {
        ctx.win.set_banner(
            match result {
                Ok(()) => format!("Exported to {}", path.display()),
                Err(e) => format!("Couldn't export: {e}"),
            }
            .into(),
        );
    }
}

fn import_settings(app: &Weak<RefCell<App>>) {
    let Some(app) = app.upgrade() else { return };
    let Some(path) = rfd::FileDialog::new()
        .set_title("Import settings")
        .add_filter("Settings", &["json"])
        .pick_file()
    else {
        return;
    };
    let parsed = std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str::<ExportFile>(&text).map_err(|e| format!("not a settings export ({e})")));
    let a = app.borrow();
    let Some(ctx) = &a.settings else { return };
    match parsed {
        Ok(file) => {
            let service = file.service.sanitised();
            fill(&ctx.win, &ctx.aux, &ctx.drives, &ctx.notify_rows, &service);
            ctx.win.set_theme_mode(file.tray.theme);
            ctx.win.set_notify(file.tray.notify);
            ctx.win.set_app_auto_check(file.tray.check_app_updates);
            ctx.win.set_banner(format!("Imported from {}. Press Save to keep it.", path.display()).into());
        }
        Err(e) => ctx.win.set_banner(format!("Couldn't import: {e}").into()),
    }
}

/// This app's version and update state, on the General page.
pub fn show_app_update(app: &App) {
    let Some(ctx) = app.settings.as_ref() else { return };
    let w = &ctx.win;
    let u = &app.app_update;
    w.set_app_checking(u.checking);
    w.set_app_downloading(u.downloading);
    w.set_app_update(u.newer.as_ref().map(|r| r.version.clone()).unwrap_or_default().into());
    let mut caption = format!("Version {} installed", pms_common::VERSION);
    if let Some(t) = u.checked_at {
        caption.push_str(&format!(" · checked {}", t.format("%H:%M")));
    }
    w.set_app_version_text(caption.into());
    w.set_app_update_note(u.note.clone().into());
}

/// Fill in and open the restore preview for one backup.
fn show_restore_preview(ctx: &mut SettingsCtx, name: &str) {
    let Some(b) = ctx.backups.iter().find(|b| b.name == name).cloned() else { return };
    let when = b
        .created
        .map(|t| t.with_timezone(&chrono::Local).format("%d %b %Y %H:%M").to_string())
        .unwrap_or_else(|| b.name.clone());
    let day = b
        .created
        .map(|t| t.with_timezone(&chrono::Local).format("%d %b").to_string())
        .unwrap_or_else(|| "then".into());
    let reason = if b.reason.is_empty() { String::new() } else { format!(" · {}", b.reason) };
    let size = if b.db_size > 0 {
        format!(
            "{} (database {}, blobs {})",
            pms_common::format_bytes(b.size),
            pms_common::format_bytes(b.db_size),
            pms_common::format_bytes(b.blobs_size)
        )
    } else {
        pms_common::format_bytes(b.size)
    };
    let made_with = match (b.plex_version.is_empty(), ctx.plex_version.is_empty()) {
        (true, _) => "Not recorded (made before 2.0.2)".to_string(),
        (false, true) => format!("Plex {}", b.plex_version),
        (false, false) if b.plex_version == ctx.plex_version => format!("Plex {} · the same as now", b.plex_version),
        (false, false) => format!("Plex {} · you have {} now", b.plex_version, ctx.plex_version),
    };
    let rows = vec![
        StatTile { label: "Made".into(), value: format!("{when}{reason}").into() },
        StatTile { label: "Size".into(), value: size.into() },
        StatTile { label: "Made with".into(), value: made_with.into() },
        StatTile {
            label: "Includes".into(),
            value: if b.includes_settings { "Database, Plex settings and registry" } else { "Database only" }.into(),
        },
        StatTile {
            label: "Integrity check".into(),
            value: match b.integrity_ok {
                Some(true) => "Passed",
                Some(false) => "Failed: this backup may be damaged",
                None => "Not recorded",
            }
            .into(),
        },
    ];
    ctx.win.set_restore_title(format!("Restore the backup from {when}?").into());
    ctx.win.set_restore_rows(ModelRc::new(VecModel::from(rows)));
    ctx.win.set_restore_warning(
        format!(
            "Plex stops while it restores. Anything watched or added since {day} is lost. \
             The current database is backed up first, so you can undo this."
        )
        .into(),
    );
    ctx.restore_name = name.to_string();
    ctx.win.set_restore_open(true);
}

/// Replace IPv4 addresses with x.x.x.x.
fn hide_ips(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        // Try to read four dot-separated numbers of 1–3 digits, not inside a longer number.
        let starts_clean = i == 0 || !(chars[i - 1].is_ascii_digit() || chars[i - 1] == '.');
        if starts_clean && chars[i].is_ascii_digit() {
            let mut j = i;
            let mut parts = 0;
            loop {
                let begin = j;
                while j < chars.len() && chars[j].is_ascii_digit() && j - begin < 4 {
                    j += 1;
                }
                let len = j - begin;
                if len == 0 || len > 3 {
                    break;
                }
                parts += 1;
                if parts == 4 || j >= chars.len() || chars[j] != '.' {
                    break;
                }
                j += 1;
            }
            let ends_clean = j >= chars.len() || !(chars[j].is_ascii_digit());
            if parts == 4 && ends_clean {
                out.push_str("x.x.x.x");
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Everything someone helping would ask for, with passwords and IP addresses taken out.
fn diagnostics() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "Plex Media Server Service diagnostics ({})", chrono::Local::now().format("%Y-%m-%d %H:%M"));
    let _ = writeln!(out, "Tray app {}", pms_common::VERSION);
    match ipc::get_status(u64::MAX) {
        Ok(st) => {
            let _ = writeln!(out, "Service {} · Plex {:?} · Plex version {}", st.service_version, st.plex, st.plex_version);
            if let Some(t) = st.running_since {
                let _ = writeln!(out, "Plex up since {}", t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"));
            }
            let _ = writeln!(out, "Watching: {}", st.watching.map(|n| n.to_string()).unwrap_or_else(|| "unknown".into()));
            if let Some(task) = &st.task {
                let _ = writeln!(out, "Running: {task}");
            }
            let r = &st.remote;
            let _ = writeln!(out, "Remote access: {} {}", r.state.describe(), r.message);
            let _ = writeln!(out, "Router set-up: {}", r.port_mapping);
            if let Some(d) = &st.last_down {
                let _ = writeln!(
                    out,
                    "Last time Plex was down: {} ({} {})",
                    d.start.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M"),
                    d.reason,
                    d.detail
                );
            }
            let _ = writeln!(out, "Plex updates: {}", st.plex_update_note);
            if !st.mqtt_status.is_empty() {
                let _ = writeln!(out, "Home Assistant: {}", st.mqtt_status);
            }
            let _ = writeln!(out, "Full control: {}", st.can_manage);
        }
        Err(e) => {
            let _ = writeln!(out, "Service: {e}");
        }
    }
    if let Ok(mut s) = ipc::get_settings() {
        if !s.notifications.mqtt_password.is_empty() {
            s.notifications.mqtt_password = "(removed)".into();
        }
        let _ = writeln!(out, "\n--- Settings ---\n{}", s.to_json());
    }
    match ipc::get_text(&Request::GetLog { lines: 200 }) {
        Ok(log) => {
            let _ = writeln!(out, "\n--- Last 200 log lines ---\n{log}");
        }
        Err(e) => {
            let _ = writeln!(out, "\n--- Log ---\nCouldn't read it: {e}");
        }
    }
    hide_ips(&out)
}

#[cfg(test)]
mod tests {
    use super::hide_ips;

    #[test]
    fn hides_ip_addresses() {
        assert_eq!(hide_ips("IP 81.2.3.4 → 203.0.113.24."), "IP x.x.x.x → x.x.x.x.");
        assert_eq!(hide_ips("version 1.42.2.10156 and 2.0.2"), "version 1.42.2.10156 and 2.0.2");
        assert_eq!(hide_ips("at 10:42, 3 drops"), "at 10:42, 3 drops");
    }
}
