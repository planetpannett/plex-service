//! Plex Media Server Service tray app 2.0.
//!
//! Left-click: the status flyout. Right-click: a native Windows menu.
//! Talks to the service on this PC through a local named pipe.

#![windows_subsystem = "windows"]

slint::include_modules!();

mod app_update;
mod history;
mod menu;
mod platform;
mod settings_ui;
mod views;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use pms_common::ipc::{self, Request};
use pms_common::{win, OptimiseInfo, PlexOutage, PlexState, RemoteOutage, RemoteState, Settings, StatusInfo};
use slint::ComponentHandle;
use tray_icon::menu::MenuEvent;
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::platform::TraySettings;

pub const FLYOUT_TITLE: &str = "Plex Media Server Service status";
pub const SETTINGS_TITLE: &str = "Plex Media Server Service settings";

/// Results from background work, handled on the UI thread.
pub enum Msg {
    Status(Result<StatusInfo, String>),
    RemoteHistory(Vec<RemoteOutage>),
    /// Every drop the service keeps, for the settings page and the history window.
    RemoteHistoryFull(Vec<RemoteOutage>),
    PlexOutages(Vec<PlexOutage>),
    Settings(Result<Settings, String>),
    Optimise(Box<OptimiseInfo>),
    Saved(Result<(), String>),
    Log(Result<String, String>),
    /// GitHub's answer about a newer version of this app. `manual`: "Check now" was pressed.
    AppUpdate { result: Result<Option<app_update::Release>, String>, manual: bool },
    /// The new Setup has been downloaded (or the download failed).
    AppUpdateReady(Result<std::path::PathBuf, String>),
    /// Answer to "Send test" on the Notifications page.
    NotifyTest(Result<String, String>),
    /// Text for "Copy diagnostics".
    Diagnostics(String),
    Error(String),
}

pub struct App {
    pub flyout: FlyoutWindow,
    pub settings: Option<settings_ui::SettingsCtx>,
    pub settings_close: bool,
    tray: TrayIcon,
    menu_actions: std::collections::HashMap<tray_icon::menu::MenuId, menu::MenuAction>,
    menu_sig: String,
    pub status: Option<StatusInfo>,
    pub status_error: String,
    pub history: Vec<RemoteOutage>,
    pub history_full: Vec<RemoteOutage>,
    last_full_fetch: Instant,
    pub history_win: Option<history::HistoryCtx>,
    pub history_close: bool,
    /// Drops less than this many minutes apart are shown as one (from the service settings).
    pub merge_minutes: i64,
    pub tray_settings: TraySettings,
    pub tx: Sender<Msg>,
    pub wake: Sender<()>,
    icon_running: Icon,
    icon_stopped: Icon,
    shown_running_icon: Option<bool>,
    flyout_visible: bool,
    flyout_shown_at: Instant,
    flyout_hidden_at: Instant,
    flyout_styled: bool,
    exit_event: Option<win::OwnedHandle>,
    exit_event_checked: Instant,
    show_event: Option<win::OwnedHandle>,
    notice: Option<(String, Instant)>,
    seen_first_status: bool,
    /// This app's own updates, from GitHub.
    pub app_update: AppUpdateState,
    started: Instant,
}

/// What's known about a newer version of this app.
#[derive(Default)]
pub struct AppUpdateState {
    pub checking: bool,
    pub downloading: bool,
    /// Set once GitHub has answered at least once this run.
    pub checked_at: Option<chrono::DateTime<chrono::Local>>,
    pub newer: Option<app_update::Release>,
    /// The last problem, shown under the version.
    pub note: String,
}

fn load_icon(id: u16) -> Icon {
    Icon::from_resource(id, None).unwrap_or_else(|_| {
        // Fallback: a plain orange square.
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            rgba.extend_from_slice(&[0xE5, 0xA0, 0x0D, 0xFF]);
        }
        Icon::from_rgba(rgba, 16, 16).expect("icon")
    })
}

/// Run a pipe call in the background and send its result back.
pub fn background(tx: &Sender<Msg>, f: impl FnOnce() -> Option<Msg> + Send + 'static) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        if let Some(m) = f() {
            let _ = tx.send(m);
        }
    });
}

/// Polls the service every 2 seconds (sooner when woken after an action).
fn spawn_poller(tx: Sender<Msg>, wake: Receiver<()>) {
    std::thread::spawn(move || {
        let mut since = u64::MAX;
        let mut last_history: Option<Instant> = None;
        loop {
            match ipc::get_status(since) {
                Ok(st) => {
                    since = st.last_seq;
                    let connected = true;
                    let _ = tx.send(Msg::Status(Ok(st)));
                    if connected && last_history.map(|t| t.elapsed() > Duration::from_secs(60)).unwrap_or(true) {
                        if let Ok(ipc::Response::RemoteHistory { outages }) =
                            ipc::call(&Request::GetRemoteHistory { days: 7 })
                        {
                            last_history = Some(Instant::now());
                            let _ = tx.send(Msg::RemoteHistory(outages));
                        }
                    }
                }
                Err(e) => {
                    since = u64::MAX;
                    let _ = tx.send(Msg::Status(Err(e.to_string())));
                }
            }
            match wake.recv_timeout(Duration::from_secs(2)) {
                Ok(()) => {
                    // Drain extra wake-ups and give the service a moment to act.
                    while wake.try_recv().is_ok() {}
                    std::thread::sleep(Duration::from_millis(400));
                    last_history = None;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    });
}

impl App {
    pub fn show_notice(&mut self, text: &str) {
        log::warn!("{text}");
        self.notice = Some((text.to_string(), Instant::now()));
        self.refresh_flyout();
    }

    pub fn apply_theme(&self, dark: bool) {
        platform::set_menu_theme(if dark { 2 } else { 1 });
        self.flyout.global::<Theme>().set_dark(dark);
        if let Some(h) = &self.history_win {
            h.win.global::<Theme>().set_dark(dark);
        }
        if let Some(s) = &self.settings {
            s.win.global::<Theme>().set_dark(dark);
            platform::set_dark_title_bar(platform::find_window(SETTINGS_TITLE), dark);
        }
    }

    /// Ask the service to do something; refresh straight after.
    pub fn send(&self, request: Request) {
        let wake = self.wake.clone();
        background(&self.tx, move || {
            let r = ipc::call(&request);
            let _ = wake.send(());
            r.err().map(|e| Msg::Error(e.to_string()))
        });
    }

    fn open_text(&self, request: Request, what: &'static str) {
        background(&self.tx, move || match ipc::get_text(&request) {
            Ok(text) => {
                if !win::shell_open(&text) {
                    return Some(Msg::Error(format!("Couldn't open {what}.")));
                }
                None
            }
            Err(e) => Some(Msg::Error(e.to_string())),
        });
    }

    pub fn open_plex(&self) {
        self.open_text(Request::GetWebLink, "Plex");
    }

    pub fn open_data_folder(&self) {
        self.open_text(Request::GetDataFolder, "the data folder");
    }

    pub fn view_log(&self) {
        background(&self.tx, || match ipc::get_text(&Request::GetLog { lines: 3000 }) {
            Ok(text) => {
                let path = std::env::temp_dir().join("Plex Media Server Service log.txt");
                if std::fs::write(&path, text).is_err() || !win::shell_open(&path.to_string_lossy()) {
                    return Some(Msg::Error("Couldn't open the log.".into()));
                }
                None
            }
            Err(e) => Some(Msg::Error(e.to_string())),
        });
    }

    /// A warning to show before something that interrupts playback, if anyone is watching.
    pub fn interrupt_warning(&self) -> Option<String> {
        let sessions = &self.status.as_ref()?.sessions;
        if sessions.is_empty() {
            return None;
        }
        let who: Vec<String> = sessions
            .iter()
            .take(5)
            .map(|s| if s.user.is_empty() { s.title.clone() } else { format!("{} ({})", s.title, s.user) })
            .collect();
        Some(format!(
            "{} watching right now:\n\n{}\n\nTheir playback will stop. Carry on?",
            sessions.len(),
            who.join("\n")
        ))
    }

    pub fn start_stop(&self) {
        match self.status.as_ref().map(|s| s.plex) {
            Some(PlexState::Running) => self.send(Request::Stop),
            Some(PlexState::Stopped) => self.send(Request::Start),
            _ => {}
        }
    }

    // ------------------------------------------------------------ status

    fn apply_status(&mut self, result: Result<StatusInfo, String>) {
        match result {
            Ok(st) => {
                if self.seen_first_status && self.tray_settings.notify {
                    for ev in st.events.iter().filter(|e| e.pc) {
                        platform::notify(&ev.title, &ev.body);
                    }
                }
                // Show finished maintenance in the flyout too, even with notifications off.
                if let Some(ev) = st.events.iter().rev().find(|e| e.kind == pms_common::EventKind::Optimise) {
                    self.notice = Some((format!("{}: {}", ev.title, ev.body), Instant::now()));
                }
                self.seen_first_status = true;
                self.status_error.clear();
                self.status = Some(st);
            }
            Err(e) => {
                self.status = None;
                self.status_error = e;
            }
        }
        self.refresh_tray();
        self.refresh_flyout();
        settings_ui::refresh_status(self);
        settings_ui::note_task(self);
    }

    fn refresh_tray(&mut self) {
        let running = self.status.as_ref().map(|s| s.plex == PlexState::Running).unwrap_or(false);
        if self.shown_running_icon != Some(running) {
            let icon = if running { self.icon_running.clone() } else { self.icon_stopped.clone() };
            let _ = self.tray.set_icon(Some(icon));
            self.shown_running_icon = Some(running);
        }
        let _ = self.tray.set_tooltip(Some(views::tooltip(self.status.as_ref())));

        let sig = menu::signature(self.status.as_ref());
        if sig != self.menu_sig {
            let built = menu::build(self.status.as_ref());
            self.tray.set_menu(Some(Box::new(built.menu)));
            self.menu_actions = built.actions;
            self.menu_sig = sig;
        }
    }

    pub fn refresh_flyout(&self) {
        let f = &self.flyout;
        let st = self.status.as_ref();
        f.set_plex_state(views::plex_state_index(st));
        f.set_status_text(views::status_text(st, &self.status_error).into());
        f.set_can_manage(st.map(|s| s.can_manage).unwrap_or(false));
        f.set_aux(views::aux_rows(st));

        match st {
            Some(s) if !matches!(s.remote.state, RemoteState::NotMonitoring) => {
                f.set_show_remote(true);
                f.set_remote_label(s.remote.state.describe().into());
                f.set_remote_tone(views::remote_tone(s.remote.state));
                let (segs, _, _) = views::segments(&self.history, 24);
                f.set_remote_segments(views::segments_model(segs));
                f.set_remote_empty(matches!(s.remote.state, RemoteState::PlexNotRunning | RemoteState::NotSignedIn | RemoteState::Off));
                f.set_remote_summary(views::flyout_remote_summary(s, &self.history).into());
            }
            _ => f.set_show_remote(false),
        }

        let notice = match (&self.notice, st.and_then(|s| s.task.clone())) {
            (Some((text, at)), _) if at.elapsed() < Duration::from_secs(12) => text.clone(),
            (_, Some(task)) => task,
            _ => String::new(),
        };
        f.set_notice(notice.into());

        f.set_watching(st.map(|s| s.sessions.len() as i32).unwrap_or(0));
        f.set_plex_update(st.and_then(|s| s.plex_update.clone()).unwrap_or_default().into());
        f.set_app_update(self.app_update.newer.as_ref().map(|r| r.version.clone()).unwrap_or_default().into());
        f.set_app_downloading(self.app_update.downloading);
    }

    // ------------------------------------------------------------ flyout

    fn toggle_flyout(&mut self, rect: Option<tray_icon::Rect>) {
        if self.flyout_visible {
            self.hide_flyout();
            return;
        }
        // The click that took focus away from the flyout also lands here: don't reopen it.
        if self.flyout_hidden_at.elapsed() < Duration::from_millis(350) {
            return;
        }
        self.refresh_flyout();
        let _ = self.flyout.show();
        self.flyout_visible = true;
        self.flyout_shown_at = Instant::now();
        let hwnd = platform::find_window(FLYOUT_TITLE);
        if !self.flyout_styled {
            platform::make_tool_window(hwnd);
            self.flyout_styled = true;
        }

        // Place it next to the tray icon, inside the screen's work area.
        let size = self.flyout.window().size();
        let (w, h) = (size.width as i32, size.height as i32);
        let (ix, iy, iw, ih) = match rect.as_ref() {
            Some(r) => (r.position.x as i32, r.position.y as i32, r.size.width as i32, r.size.height as i32),
            None => (i32::MAX / 2, i32::MAX / 2, 0, 0),
        };
        let (left, top, right, bottom) = platform::work_area_at(ix.min(100_000), iy.min(100_000));
        let gap = 8;
        let mut x = ix + iw / 2 - w / 2;
        let mut y = if iy + ih / 2 > (top + bottom) / 2 { iy - h - gap } else { iy + ih + gap };
        if rect.is_none() {
            x = right - w - gap;
            y = bottom - h - gap;
        }
        x = x.clamp(left + gap, (right - w - gap).max(left + gap));
        y = y.clamp(top + gap, (bottom - h - gap).max(top + gap));
        self.flyout.window().set_position(slint::PhysicalPosition::new(x, y));
        platform::bring_to_front(hwnd);
    }

    pub fn hide_flyout(&mut self) {
        if self.flyout_visible {
            let _ = self.flyout.hide();
            self.flyout_visible = false;
            self.flyout_hidden_at = Instant::now();
        }
    }

    // ------------------------------------------------------------ timer

    fn tick(&mut self, rx: &Receiver<Msg>) {
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Msg::Status(r) => self.apply_status(r),
                Msg::RemoteHistoryFull(h) => {
                    self.history_full = h;
                    self.last_full_fetch = Instant::now();
                    settings_ui::refresh_drops(self);
                    history::refresh(self);
                }
                Msg::RemoteHistory(h) => {
                    self.history = h;
                    self.refresh_flyout();
                    settings_ui::refresh_status(self);
                }
                Msg::AppUpdate { result, manual } => self.app_update_result(result, manual),
                Msg::AppUpdateReady(result) => self.app_update_ready(result),
                Msg::Error(e) => {
                    self.show_notice(&e);
                    if let Some(s) = &self.settings {
                        s.win.set_banner(e.into());
                    }
                }
                other => settings_ui::handle(self, other),
            }
        }

        // Look for a newer version of this app once a day.
        self.maybe_check_app_update();

        // Hide the flyout when it loses focus.
        if self.flyout_visible && self.flyout_shown_at.elapsed() > Duration::from_millis(400) {
            let hwnd = platform::find_window(FLYOUT_TITLE);
            if platform::foreground_window() != hwnd {
                self.hide_flyout();
            }
        }

        if self.settings_close {
            self.settings_close = false;
            if let Some(s) = self.settings.take() {
                settings_ui::remember_place(self, &s);
                let _ = s.win.hide();
            }
            // Undo a theme previewed but not saved.
            self.apply_theme(self.tray_settings.dark());
        }

        if self.history_close {
            self.history_close = false;
            if let Some(h) = self.history_win.take() {
                let _ = h.win.hide();
            }
        }

        // Keep the full drop history fresh while a window shows it.
        if (self.settings.is_some() || self.history_win.is_some())
            && self.last_full_fetch.elapsed() > Duration::from_secs(60)
        {
            self.last_full_fetch = Instant::now();
            history::request_full(self);
        }

        // The tray app was started again: show the flyout.
        if let Some(ev) = &self.show_event {
            if win::event_is_set(ev) && !self.flyout_visible {
                self.flyout_hidden_at = Instant::now() - Duration::from_secs(5);
                self.toggle_flyout(None);
            }
        }

        // Setup asks every tray to close before an upgrade.
        if self.exit_event.is_none() && self.exit_event_checked.elapsed() > Duration::from_secs(30) {
            self.exit_event = win::open_tray_exit_event();
            self.exit_event_checked = Instant::now();
        }
        if let Some(ev) = &self.exit_event {
            if win::event_is_set(ev) {
                log::info!("Asked to close (Plex Media Server Service is being upgraded).");
                // An automatic update closes the tray with nobody there to open it again.
                if self.status.as_ref().map(|s| s.app_updating).unwrap_or(false) {
                    platform::reopen_later(Duration::from_secs(150));
                }
                let _ = slint::quit_event_loop();
            }
        }
    }

    fn on_tray_event(&mut self, event: TrayIconEvent) {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } = event {
            self.toggle_flyout(Some(rect));
        }
    }

    fn on_menu_event(app: &Rc<RefCell<App>>, event: MenuEvent) {
        let action = app.borrow().menu_actions.get(&event.id).cloned();
        let Some(action) = action else { return };
        match action {
            menu::MenuAction::OpenPlex => app.borrow().open_plex(),
            menu::MenuAction::Restart | menu::MenuAction::Stop => {
                let warning = app.borrow().interrupt_warning();
                if let Some(w) = warning {
                    if !platform::confirm("Plex is in use", &w) {
                        return;
                    }
                }
                let request = if matches!(action, menu::MenuAction::Restart) { Request::Restart } else { Request::Stop };
                app.borrow().send(request);
            }
            menu::MenuAction::Start => app.borrow().send(Request::Start),
            menu::MenuAction::OpenAux(url) => {
                win::shell_open(&url);
            }
            menu::MenuAction::DataFolder => app.borrow().open_data_folder(),
            menu::MenuAction::ViewLog => app.borrow().view_log(),
            menu::MenuAction::Settings => settings_ui::open(app),
            menu::MenuAction::Exit => {
                let _ = slint::quit_event_loop();
            }
        }
    }
}

/// Install the Plex update, after a warning if anyone is watching.
pub fn install_update(app: &Rc<RefCell<App>>) {
    let (version, warning) = {
        let a = app.borrow();
        (a.status.as_ref().and_then(|s| s.plex_update.clone()), a.interrupt_warning())
    };
    let Some(version) = version else { return };
    let question = match warning {
        Some(w) => format!("Install Plex {version} now? Plex restarts to update.\n\n{w}"),
        None => format!("Install Plex {version} now? Plex restarts to update, which takes a minute or two."),
    };
    if platform::confirm("Update Plex", &question) {
        app.borrow().send(Request::InstallPlexUpdate);
    }
}

fn wire_flyout(app: &Rc<RefCell<App>>) {
    let flyout = app.borrow().flyout.clone_strong();
    let a = Rc::downgrade(app);
    flyout.on_open_plex(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().open_plex();
            a.borrow_mut().hide_flyout();
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_restart_plex(move || {
        if let Some(a) = a.upgrade() {
            let warning = a.borrow().interrupt_warning();
            if let Some(w) = warning {
                if !platform::confirm("Plex is in use", &w) {
                    return;
                }
            }
            a.borrow().send(Request::Restart);
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_start_stop(move || {
        if let Some(a) = a.upgrade() {
            let running = a.borrow().status.as_ref().map(|s| s.plex == PlexState::Running).unwrap_or(false);
            if running {
                let warning = a.borrow().interrupt_warning();
                if let Some(w) = warning {
                    if !platform::confirm("Plex is in use", &w) {
                        return;
                    }
                }
            }
            a.borrow().start_stop();
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_install_update(move || {
        if let Some(a) = a.upgrade() {
            install_update(&a);
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_install_app_update(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().install_app_update();
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_open_settings(move || {
        if let Some(a) = a.upgrade() {
            a.borrow_mut().hide_flyout();
            settings_ui::open(&a);
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_open_data(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().open_data_folder();
            a.borrow_mut().hide_flyout();
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_view_log(move || {
        if let Some(a) = a.upgrade() {
            a.borrow().view_log();
            a.borrow_mut().hide_flyout();
        }
    });
    flyout.on_exit_app(|| {
        let _ = slint::quit_event_loop();
    });
    let a = Rc::downgrade(app);
    flyout.on_aux_open(move |name| {
        if let Some(a) = a.upgrade() {
            let url = a
                .borrow()
                .status
                .as_ref()
                .and_then(|s| s.aux.iter().find(|x| x.name == name.as_str()).map(|x| x.url.clone()));
            if let Some(url) = url.filter(|u| !u.is_empty()) {
                win::shell_open(&url);
            }
        }
    });
    let a = Rc::downgrade(app);
    flyout.on_aux_toggle(move |name| {
        if let Some(a) = a.upgrade() {
            let running = a
                .borrow()
                .status
                .as_ref()
                .and_then(|s| s.aux.iter().find(|x| x.name == name.as_str()).map(|x| x.running))
                .unwrap_or(false);
            let name = name.to_string();
            a.borrow().send(if running { Request::StopAux { name } } else { Request::StartAux { name } });
        }
    });
}

fn main() {
    let log_dir = win::roaming_app_data().join("Plex Service");
    pms_common::logger::init(&log_dir, "PlexServiceTray", 7, false);

    if !platform::single_instance() {
        // Already running: ask that copy to open its flyout instead.
        platform::signal_show_event();
        return;
    }
    log::info!("Tray app {} starting.", pms_common::VERSION);

    let tray_settings = TraySettings::load();
    let flyout = match FlyoutWindow::new() {
        Ok(f) => f,
        Err(e) => {
            log::error!("Couldn't create the tray window: {e}");
            platform::alert("Plex Media Server Service", &format!("The tray app couldn't start: {e}"));
            return;
        }
    };
    flyout.global::<Theme>().set_dark(tray_settings.dark());
    // Before the tray icon (and its menu) is created.
    platform::set_menu_theme(tray_settings.theme);

    let icon_running = load_icon(2);
    let icon_stopped = load_icon(3);
    let built = menu::build(None);
    let tray = match TrayIconBuilder::new()
        .with_tooltip("Plex Media Server: connecting…")
        .with_icon(icon_stopped.clone())
        .with_menu(Box::new(built.menu))
        .with_menu_on_left_click(false)
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            log::error!("Couldn't add the tray icon: {e}");
            return;
        }
    };

    let (tx, rx) = mpsc::channel::<Msg>();
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    spawn_poller(tx.clone(), wake_rx);

    let app = Rc::new(RefCell::new(App {
        flyout,
        settings: None,
        settings_close: false,
        tray,
        menu_actions: built.actions,
        menu_sig: menu::signature(None),
        status: None,
        status_error: String::new(),
        history: Vec::new(),
        history_full: Vec::new(),
        last_full_fetch: Instant::now(),
        history_win: None,
        history_close: false,
        merge_minutes: 5,
        tray_settings,
        tx,
        wake: wake_tx,
        icon_running,
        icon_stopped,
        shown_running_icon: Some(false),
        flyout_visible: false,
        flyout_shown_at: Instant::now(),
        flyout_hidden_at: Instant::now() - Duration::from_secs(5),
        flyout_styled: false,
        exit_event: win::open_tray_exit_event(),
        exit_event_checked: Instant::now(),
        show_event: platform::create_show_event(),
        notice: None,
        seen_first_status: false,
        app_update: AppUpdateState::default(),
        started: Instant::now(),
    }));
    wire_flyout(&app);

    // Everything from other threads and from the tray icon is handled here, on the UI thread.
    let timer = slint::Timer::default();
    let a = app.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if let Ok(mut app) = a.try_borrow_mut() {
                app.on_tray_event(ev);
            }
        }
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            App::on_menu_event(&a, ev);
        }
        // Skipped while a dialog opened from a callback is still running.
        if let Ok(mut app) = a.try_borrow_mut() {
            app.tick(&rx);
        }
    });

    if let Err(e) = slint::run_event_loop_until_quit() {
        log::error!("Tray app event loop ended: {e}");
    }
    log::info!("Tray app closed.");
    drop(timer);
    drop(app);
}

// ---------------------------------------------------------------- this app's own updates

impl App {
    /// Once a day (and a minute after start-up), if switched on.
    fn maybe_check_app_update(&mut self) {
        if !self.tray_settings.check_app_updates || self.app_update.checking || self.app_update.downloading {
            return;
        }
        let due = match self.tray_settings.last_app_update_check {
            None => true,
            Some(t) => chrono::Utc::now() - t > chrono::Duration::hours(24),
        };
        // Give the PC a minute after sign-in before going online.
        if due && self.started.elapsed() > Duration::from_secs(60) {
            self.check_app_update(false);
        }
    }

    /// Ask GitHub for the newest release, in the background.
    pub fn check_app_update(&mut self, manual: bool) {
        if self.app_update.checking {
            return;
        }
        self.app_update.checking = true;
        self.tray_settings.last_app_update_check = Some(chrono::Utc::now());
        self.tray_settings.save();
        settings_ui::show_app_update(self);
        background(&self.tx, move || Some(Msg::AppUpdate { result: app_update::check(), manual }));
    }

    fn app_update_result(&mut self, result: Result<Option<app_update::Release>, String>, manual: bool) {
        self.app_update.checking = false;
        match result {
            Ok(newer) => {
                self.app_update.checked_at = Some(chrono::Local::now());
                self.app_update.note.clear();
                if let Some(rel) = &newer {
                    log::info!("Version {} of this app is available (running {}).", rel.version, pms_common::VERSION);
                    if !manual && self.tray_settings.app_update_announced != rel.version {
                        self.tray_settings.app_update_announced = rel.version.clone();
                        self.tray_settings.save();
                        platform::notify(
                            &format!("Plex Media Server Service {} is available", rel.version),
                            "Open Settings › General to install it. Your settings are kept.",
                        );
                    }
                }
                self.app_update.newer = newer;
            }
            Err(e) => {
                log::warn!("Update check failed: {e}");
                // A failed automatic check stays quiet; try again in a day.
                if manual {
                    self.app_update.note = e;
                }
            }
        }
        settings_ui::show_app_update(self);
        self.refresh_flyout();
    }

    /// Download the new Setup, then run it.
    pub fn install_app_update(&mut self) {
        let Some(rel) = self.app_update.newer.clone() else { return };
        if self.app_update.downloading {
            return;
        }
        self.app_update.downloading = true;
        self.app_update.note.clear();
        settings_ui::show_app_update(self);
        self.refresh_flyout();
        background(&self.tx, move || Some(Msg::AppUpdateReady(app_update::download(&rel))));
    }

    fn app_update_ready(&mut self, result: Result<std::path::PathBuf, String>) {
        self.app_update.downloading = false;
        match result {
            Ok(path) => {
                log::info!("Starting {} to update this app.", path.display());
                if win::shell_open(&path.to_string_lossy()) {
                    self.app_update.note = "Setup is running. It closes this window and the tray while it updates.".into();
                } else {
                    self.app_update.note = "Setup didn't start (was the Windows prompt declined?). Press Install to try again.".into();
                }
            }
            Err(e) => {
                log::warn!("Update download failed: {e}");
                self.app_update.note = e;
            }
        }
        settings_ui::show_app_update(self);
        self.refresh_flyout();
    }
}
