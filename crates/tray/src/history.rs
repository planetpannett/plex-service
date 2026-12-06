//! The "View all" window: every remote access drop kept, with filters, details and CSV export.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use chrono::{DateTime, Utc};
use pms_common::ipc::{self, Request, Response};
use pms_common::RemoteOutage;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::views::{self, DropGroup};
use crate::{background, platform, App, HistoryWindow, Msg, Theme};

pub const HISTORY_TITLE: &str = "Plex Media Server Service remote access history";

pub struct HistoryCtx {
    pub win: HistoryWindow,
    /// The groups shown, in the order of the rows.
    shown: Vec<DropGroup>,
    /// Pick the drop at this time once the list is built.
    focus: Option<DateTime<Utc>>,
}

/// Ask the service for every drop it keeps.
pub fn request_full(app: &App) {
    background(&app.tx, || match ipc::call(&Request::GetRemoteHistory { days: 365 }) {
        Ok(Response::RemoteHistory { outages }) => Some(Msg::RemoteHistoryFull(outages)),
        _ => None,
    });
}

/// Open the window (or bring it forward), optionally on the drop at `focus`.
/// `range`: 0 = 24 hours, 1 = 7 days, 2 = 31 days, 3 = everything.
pub fn open(app: &Rc<RefCell<App>>, focus: Option<DateTime<Utc>>, range: Option<i32>) {
    let existing = app.borrow().history_win.as_ref().map(|h| h.win.clone_strong());
    if let Some(win) = existing {
        if let Some(r) = range {
            win.set_range(r);
        }
        if let Some(h) = app.borrow_mut().history_win.as_mut() {
            h.focus = focus;
        }
        refresh(&mut app.borrow_mut());
        let _ = win.show();
        platform::bring_to_front(platform::find_window(HISTORY_TITLE));
        return;
    }

    let win = match HistoryWindow::new() {
        Ok(w) => w,
        Err(e) => {
            log::error!("Couldn't open the history window: {e}");
            return;
        }
    };
    win.global::<Theme>().set_dark(app.borrow().tray_settings.dark());
    win.set_range(range.unwrap_or(2));

    win.on_start_drag(|| platform::start_window_drag(platform::find_window(HISTORY_TITLE)));
    win.on_start_resize(|| platform::start_window_resize(platform::find_window(HISTORY_TITLE)));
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
    win.on_close_window(move || close_later(&a));
    let a = Rc::downgrade(app);
    win.window().on_close_requested(move || {
        close_later(&a);
        slint::CloseRequestResponse::HideWindow
    });
    let a = Rc::downgrade(app);
    win.on_filters_changed(move || {
        if let Some(a) = a.upgrade() {
            if let Ok(mut a) = a.try_borrow_mut() {
                refresh(&mut a);
            }
        }
    });
    let a = Rc::downgrade(app);
    win.on_row_chosen(move |i| {
        if let Some(a) = a.upgrade() {
            if let Some(h) = &a.borrow().history_win {
                show_details(h, i);
            };
        }
    });
    let a = Rc::downgrade(app);
    win.on_export_csv(move || export(&a));

    let _ = win.show();
    {
        let mut a = app.borrow_mut();
        a.history_win = Some(HistoryCtx { win, shown: Vec::new(), focus });
        refresh(&mut a);
        request_full(&a);
    }
}

fn close_later(app: &Weak<RefCell<App>>) {
    if let Some(a) = app.upgrade() {
        if let Ok(mut a) = a.try_borrow_mut() {
            a.history_close = true;
        }
    }
}

fn in_range(range: i32, history: &[RemoteOutage]) -> Vec<RemoteOutage> {
    let now = Utc::now();
    let hours = match range {
        0 => 24,
        1 => 24 * 7,
        2 => 24 * 31,
        _ => return history.to_vec(),
    };
    let from = now - chrono::Duration::hours(hours);
    history.iter().filter(|o| o.end.unwrap_or(now) >= from).cloned().collect()
}

/// Rebuild the list from the drops the app has, using the window's filters.
pub fn refresh(app: &mut App) {
    let merge = app.merge_minutes;
    let all = app.history_full.clone();
    let Some(h) = app.history_win.as_mut() else { return };
    let range = h.win.get_range();
    let sort = h.win.get_sort();
    let raw = in_range(range, &all);
    let mut groups = views::group_drops(&raw, merge);
    match sort {
        1 => groups.sort_by(|a, b| b.down_secs.cmp(&a.down_secs)),
        2 => groups.sort_by(|a, b| a.cause().cmp(&b.cause()).then(b.start.cmp(&a.start))),
        _ => groups.sort_by(|a, b| b.start.cmp(&a.start)),
    }
    let rows: Vec<crate::DropRow> = groups.iter().enumerate().map(|(i, g)| views::drop_row(g, i as i32)).collect();
    let merged = raw.len().saturating_sub(groups.len());
    h.win.set_count_text(
        match (groups.len(), merged) {
            (0, _) => String::new(),
            (1, _) => "1 drop".to_string(),
            (n, 0) => format!("{n} drops"),
            (n, m) => format!("{n} drops ({} recorded; {m} merged because they were close together)", raw.len()),
        }
        .into(),
    );
    h.win.set_rows(ModelRc::new(VecModel::from(rows)));
    h.shown = groups;

    // Pick a drop: the one asked for, else keep nothing selected.
    let pick = h.focus.take().and_then(|t| {
        let near = |g: &DropGroup| {
            let end = g.end.unwrap_or_else(Utc::now);
            if t >= g.start && t <= end {
                0
            } else if t < g.start {
                (g.start - t).num_seconds()
            } else {
                (t - end).num_seconds()
            }
        };
        h.shown.iter().enumerate().min_by_key(|(_, g)| near(g)).map(|(i, _)| i as i32)
    });
    match pick {
        Some(i) => {
            h.win.set_selected(i);
            show_details(h, i);
        }
        None => {
            h.win.set_selected(-1);
            h.win.set_details_title(SharedString::default());
            h.win.set_details(SharedString::default());
        }
    }
}

fn show_details(h: &HistoryCtx, i: i32) {
    if let Some(g) = h.shown.get(i.max(0) as usize) {
        let (title, text) = views::drop_details(g);
        h.win.set_details_title(title.into());
        h.win.set_details(text.into());
    }
}

fn export(app: &Weak<RefCell<App>>) {
    let Some(app) = app.upgrade() else { return };
    let (range, all) = {
        let a = app.borrow();
        let Some(h) = &a.history_win else { return };
        (h.win.get_range(), a.history_full.clone())
    };
    let raw = in_range(range, &all);
    let name = format!("Remote access drops {}.csv", chrono::Local::now().format("%Y-%m-%d"));
    let Some(path) = rfd::FileDialog::new()
        .set_title("Export remote access drops")
        .set_file_name(name.as_str())
        .add_filter("CSV", &["csv"])
        .save_file()
    else {
        return;
    };
    let result = std::fs::write(&path, views::drops_csv(&raw));
    let a = app.borrow();
    if let Some(h) = &a.history_win {
        h.win.set_message(
            match result {
                Ok(()) => format!("Saved {} drops to {}", raw.len(), path.display()),
                Err(e) => format!("Couldn't save: {e}"),
            }
            .into(),
        );
    }
}
