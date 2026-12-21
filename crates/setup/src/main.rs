//! Plex Media Server Service Setup.
//!
//! Finds any earlier version, closes the tray apps and stops the service, keeps a copy of
//! the settings, then runs the packed .msi (which removes the old version and installs this
//! one in a single step that Windows rolls back if anything fails), starts the service and
//! reopens the tray app.

#![windows_subsystem = "windows"]

slint::include_modules!();

mod detect;
mod msi;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pms_common::{win, SERVICE_NAME, VERSION};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};
use windows_service::service::{ServiceAccess, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

static MSI_BYTES: &[u8] = include_bytes!(env!("PMS_MSI_PATH"));

struct Found {
    product: Option<detect::Existing>,
    service: detect::ServiceInfo,
    trays: usize,
}

#[derive(Clone)]
struct Choices {
    folder: String,
    account: String,
    password: String,
    tray_signin: bool,
    start_menu: bool,
}

/// Where install progress goes: the window, or nowhere (`--quiet`, run by the service for an
/// automatic update).
#[derive(Clone)]
enum Ui {
    Window(Weak<SetupWindow>),
    Quiet,
}

impl Ui {
    fn update(&self, f: impl FnOnce(SetupWindow) + Send + 'static) {
        if let Ui::Window(w) = self {
            let _ = w.upgrade_in_event_loop(f);
        }
    }

    fn quiet(&self) -> bool {
        matches!(self, Ui::Quiet)
    }
}

fn line(label: &str, value: &str, tone: i32) -> StatusLine {
    StatusLine { label: label.into(), value: value.into(), tone }
}

fn setup_log() -> PathBuf {
    std::env::temp_dir().join("Plex Media Server Service Setup.log")
}

// ---------------------------------------------------------------- steps shown while installing

const STEP_TRAY: usize = 0;
const STEP_SERVICE: usize = 1;
const STEP_BACKUP: usize = 2;
const STEP_INSTALL: usize = 3;
const STEP_START: usize = 4;
const STEP_REOPEN: usize = 5;

fn set_step(ui: &Ui, index: usize, state: i32, text: Option<String>, time: Option<String>) {
    if let (Ui::Quiet, Some(t)) = (ui, &text) {
        log::info!("{t}");
    }
    ui.update(move |w| {
        let steps = w.get_steps();
        if let Some(mut row) = steps.row_data(index) {
            row.phase = state;
            if let Some(t) = text {
                row.text = t.into();
            }
            if let Some(t) = time {
                row.time = t.into();
            }
            steps.set_row_data(index, row);
        }
    });
}

fn took(start: Instant) -> String {
    let s = start.elapsed().as_secs();
    if s == 0 {
        "< 1 s".into()
    } else if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min {} s", s / 60, s % 60)
    }
}

fn open_service(access: ServiceAccess) -> Option<windows_service::service::Service> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    manager.open_service(SERVICE_NAME, access).ok()
}

fn wait_for_state(want: ServiceState, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        match open_service(ServiceAccess::QUERY_STATUS).and_then(|s| s.query_status().ok()) {
            Some(st) if st.current_state == want => return true,
            None if want == ServiceState::Stopped => return true,
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// Ask every tray app (all users) to close, then end any that don't.
fn close_trays() -> usize {
    let before = win::find_processes("PlexServiceTray").len();
    if before == 0 {
        return 0;
    }
    let event = win::create_tray_exit_event();
    if let Some(ev) = &event {
        win::set_event(ev, true);
    }
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) && !win::find_processes("PlexServiceTray").is_empty() {
        std::thread::sleep(Duration::from_millis(250));
    }
    // 1.x trays don't know about the event.
    for pid in win::find_processes("PlexServiceTray") {
        win::close_or_kill(pid, Duration::from_secs(3));
    }
    if let Some(ev) = &event {
        win::set_event(ev, false);
    }
    before
}

/// Copy the service's settings and history somewhere safe before upgrading.
fn backup_settings(account: &str) -> Result<Option<PathBuf>, String> {
    let Some(dir) = detect::service_data_dir(account) else { return Ok(None) };
    if !dir.is_dir() {
        return Ok(None);
    }
    let program_data = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let dest = program_data
        .join("Plex Service")
        .join("Setup backups")
        .join(chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string());
    std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let mut copied = 0;
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        let p = entry.path();
        let is_settings = p
            .extension()
            .map(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("txt"))
            .unwrap_or(false);
        if p.is_file() && is_settings {
            std::fs::copy(&p, dest.join(entry.file_name())).map_err(|e| e.to_string())?;
            copied += 1;
        }
    }
    Ok((copied > 0).then_some(dest))
}

/// Start the tray app as the signed-in user (not as administrator), via Explorer.
fn launch_tray(folder: &str) {
    let exe = Path::new(folder).join("PlexServiceTray.exe");
    if !exe.is_file() {
        return;
    }
    let windir = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let _ = std::process::Command::new(windir.join("explorer.exe")).arg(&exe).spawn();
}

/// Returns true when the install worked.
fn run_install(ui: Ui, choices: Choices, found_trays: usize, upgrading: bool) -> bool {
    // ".\\Administrator" → "PC-NAME\\Administrator": the installer can't look up the short form.
    let account = detect::full_account_name(&choices.account);

    // 1. Tray apps
    let t = Instant::now();
    set_step(&ui, STEP_TRAY, 1, None, None);
    let closed = close_trays();
    if closed > 0 {
        set_step(&ui, STEP_TRAY, 2, Some(format!("Closed the tray app ({closed})")), Some(took(t)));
    } else {
        set_step(&ui, STEP_TRAY, 4, Some("No tray app was open".into()), None);
    }

    // 2. Service
    let t = Instant::now();
    set_step(&ui, STEP_SERVICE, 1, None, None);
    let svc = open_service(ServiceAccess::QUERY_STATUS | ServiceAccess::STOP);
    let was_running = svc
        .as_ref()
        .and_then(|s| s.query_status().ok())
        .map(|s| s.current_state != ServiceState::Stopped)
        .unwrap_or(false);
    if was_running {
        log::info!("Stopping the service.");
        if let Some(s) = &svc {
            let _ = s.stop();
        }
        if wait_for_state(ServiceState::Stopped, Duration::from_secs(120)) {
            set_step(&ui, STEP_SERVICE, 2, Some("Stopped the service and Plex".into()), Some(took(t)));
        } else {
            set_step(&ui, STEP_SERVICE, 3, Some("The service didn't stop within 2 minutes".into()), Some(took(t)));
        }
    } else {
        set_step(&ui, STEP_SERVICE, 4, Some("The service wasn't running".into()), None);
    }
    drop(svc);

    // 3. Settings backup
    let t = Instant::now();
    set_step(&ui, STEP_BACKUP, 1, None, None);
    match backup_settings(&account) {
        Ok(Some(dir)) => {
            log::info!("Settings backed up to {}", dir.display());
            set_step(&ui, STEP_BACKUP, 2, None, Some(took(t)));
        }
        Ok(None) => set_step(&ui, STEP_BACKUP, 4, Some("No settings to back up yet".into()), None),
        Err(e) => {
            log::warn!("Settings backup failed: {e}");
            set_step(&ui, STEP_BACKUP, 3, Some(format!("Couldn't back up the settings: {e}")), None);
        }
    }

    // 4. Windows Installer
    let t = Instant::now();
    set_step(&ui, STEP_INSTALL, 1, None, None);
    let msi_path = std::env::temp_dir().join(format!("PlexMediaServerService-{VERSION}.msi"));
    let outcome = match std::fs::write(&msi_path, MSI_BYTES) {
        Ok(()) => {
            let mut folder = choices.folder.trim().to_string();
            if !folder.ends_with('\\') {
                folder.push('\\');
            }
            let command = [
                msi::prop("INSTALLDIR", &folder),
                msi::prop("SERVICE_USERNAME", &account),
                msi::prop("SERVICE_PASSWORD", &choices.password),
                format!("TRAY_AUTOSTART={}", if choices.tray_signin { "1" } else { "0" }),
                format!("STARTMENU_SHORTCUT={}", if choices.start_menu { "1" } else { "0" }),
                "REBOOT=ReallySuppress".to_string(),
                "MSIRESTARTMANAGERCONTROL=Disable".to_string(),
            ]
            .join(" ");
            let ui2 = ui.clone();
            msi::install(
                &msi_path,
                &command,
                &setup_log(),
                Box::new(move |fraction, text| {
                    ui2.update(move |w| {
                        if fraction >= 0.0 {
                            w.set_progress(0.15 + fraction * 0.7);
                        }
                        if !text.is_empty() {
                            w.set_install_text(text.into());
                        }
                    });
                }),
            )
        }
        Err(e) => msi::Outcome { code: 1603, last_error: format!("Couldn't unpack the installer: {e}") },
    };
    let _ = std::fs::remove_file(&msi_path);

    if !outcome.ok() {
        log::error!("Install failed: {}", outcome.describe());
        set_step(&ui, STEP_INSTALL, 3, None, Some(took(t)));
        // Windows Installer has rolled back: put the old version back to work.
        if was_running {
            if let Some(s) = open_service(ServiceAccess::START | ServiceAccess::QUERY_STATUS) {
                let _ = s.start::<&str>(&[]);
            }
        }
        if found_trays > 0 && !ui.quiet() {
            if let Some(dir) = detect::installed_product().map(|p| p.location).filter(|l| !l.is_empty()) {
                launch_tray(&dir);
            }
        }
        let message = outcome.describe();
        ui.update(move |w| {
            w.set_success(false);
            w.set_finish_title(if upgrading { "The upgrade didn't finish".into() } else { "The install didn't finish".into() });
            w.set_finish_text(
                format!("{message} Nothing was changed: the version you had is back and running.").into(),
            );
            w.set_results(ModelRc::new(VecModel::from(Vec::<StatusLine>::new())));
            w.set_log_path(setup_log().to_string_lossy().to_string().into());
            w.set_page(3);
        });
        return false;
    }
    set_step(&ui, STEP_INSTALL, 2, Some(format!("Installed version {VERSION}")), Some(took(t)));
    // Remember the service account's password (in Windows' protected store, for administrators
    // only), so automatic updates can reinstall the service without asking for it.
    if !ui.quiet() {
        if detect::is_local_system(&account) || choices.password.is_empty() {
            let _ = win::delete_account_secret();
        } else if let Err(e) = win::store_account_secret(&account, &choices.password) {
            log::warn!("Couldn't store the account for automatic updates: {e}");
        }
    }

    // 5. Service running?
    let t = Instant::now();
    set_step(&ui, STEP_START, 1, None, None);
    ui.update(|w| w.set_progress(0.9));
    if !wait_for_state(ServiceState::Running, Duration::from_secs(20)) {
        if let Some(s) = open_service(ServiceAccess::START | ServiceAccess::QUERY_STATUS) {
            let _ = s.start::<&str>(&[]);
        }
    }
    let service_ok = wait_for_state(ServiceState::Running, Duration::from_secs(30));
    let pipe_ok = service_ok && pms_common::ipc::wait_for_service(Duration::from_secs(30));
    // Give Plex a moment to come up.
    let mut plex_up = false;
    if pipe_ok {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(45) {
            if let Ok(st) = pms_common::ipc::get_status(u64::MAX) {
                if st.plex == pms_common::PlexState::Running {
                    plex_up = true;
                    break;
                }
                if st.plex == pms_common::PlexState::Stopped && !st.plex_installed {
                    break;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
    set_step(
        &ui,
        STEP_START,
        if service_ok { 2 } else { 3 },
        Some(if service_ok { "Started the service and Plex".into() } else { "The service didn't start".into() }),
        Some(took(t)),
    );

    // 6. Tray app
    let t = Instant::now();
    if ui.quiet() {
        // The tray apps reopen by themselves (they saw the service start this update).
        set_step(&ui, STEP_REOPEN, 4, Some("Tray app reopens by itself".into()), None);
    } else if found_trays > 0 || choices.tray_signin {
        set_step(&ui, STEP_REOPEN, 1, None, None);
        launch_tray(choices.folder.trim());
        set_step(&ui, STEP_REOPEN, 2, None, Some(took(t)));
    } else {
        set_step(&ui, STEP_REOPEN, 4, Some("Tray app not opened".into()), None);
    }

    let results = vec![
        if service_ok && plex_up {
            line("Service running · Plex is up", "", 0)
        } else if service_ok {
            line("Service running · Plex is starting (see the tray app)", "", 1)
        } else {
            line("The service didn't start. Check the account and password in Services, or run Setup again.", "", 2)
        },
        line(
            if found_trays > 0 || choices.tray_signin { "Tray app reopened" } else { "Tray app: open it from the Start menu" },
            "",
            if found_trays > 0 || choices.tray_signin { 0 } else { 3 },
        ),
        line("Remote access check starts 3 minutes after Plex is up", "", 3),
    ];
    let elapsed = took(t);
    let _ = elapsed;
    let ok = service_ok;
    ui.update(move |w| {
        w.set_progress(1.0);
        w.set_success(true);
        w.set_finish_title(
            if upgrading { format!("Upgraded to {VERSION}") } else { format!("Installed {VERSION}") }.into(),
        );
        w.set_finish_text(
            if upgrading {
                "Your settings came across unchanged.".into()
            } else {
                "Open the tray app's settings to add auxiliary apps, drive mappings and the Optimise schedule.".into()
            },
        );
        w.set_results(ModelRc::new(VecModel::from(results)));
        w.set_page(3);
    });
    ok
}

fn main() {
    let log_dir = std::env::temp_dir();
    pms_common::logger::init(&log_dir, "PlexServiceSetup", 3, false);
    log::info!("Setup {VERSION} starting.");

    if std::env::args().skip(1).any(|a| a.eq_ignore_ascii_case("--quiet")) {
        std::process::exit(quiet_upgrade());
    }

    let ui = match SetupWindow::new() {
        Ok(w) => w,
        Err(e) => {
            let _ = rfd::MessageDialog::new()
                .set_title("Plex Media Server Service Setup")
                .set_description(format!("Setup couldn't start: {e}"))
                .show();
            return;
        }
    };
    ui.global::<Theme>().set_dark(
        win::reg_get_dword(
            win::Hive::CurrentUser,
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "AppsUseLightTheme",
        ) != Some(1),
    );
    ui.set_version(VERSION.into());

    // ---- what's here already
    let found = Found {
        product: detect::installed_product(),
        service: detect::service_info(),
        trays: detect::tray_count(),
    };
    let existing_version = found.product.as_ref().map(|p| p.version.clone()).unwrap_or_default();
    let order = if existing_version.is_empty() {
        None
    } else {
        Some(detect::compare_versions(&existing_version, VERSION))
    };
    let upgrading = matches!(order, Some(std::cmp::Ordering::Less));
    let repairing = matches!(order, Some(std::cmp::Ordering::Equal));
    let newer = matches!(order, Some(std::cmp::Ordering::Greater));
    let action = if upgrading { "Upgrade" } else if repairing { "Repair" } else { "Install" };
    ui.set_action_word(action.into());

    let mut rows = Vec::new();
    if let Some(p) = &found.product {
        if upgrading {
            rows.push(line("Version", &format!("{} → {VERSION}", p.version), 1));
        } else {
            rows.push(line("Installed now", &format!("Plex Media Server Service {}", p.version), 3));
        }
    }
    if found.service.exists {
        rows.push(line(
            "Service",
            if found.service.running { "Running" } else { "Stopped" },
            if found.service.running { 0 } else { 3 },
        ));
    }
    if found.product.is_some() {
        rows.push(line(
            "Tray app",
            &match found.trays {
                0 => "Not open".to_string(),
                1 => "Open for 1 user".to_string(),
                n => format!("Open for {n} users"),
            },
            3,
        ));
    }
    let plex = detect::plex_installed();
    rows.push(line(
        "Plex Media Server",
        &plex.clone().map(|v| format!("Installed ({v})")).unwrap_or_else(|| "Not found".into()),
        if plex.is_some() { 0 } else { 2 },
    ));
    ui.set_found(ModelRc::new(VecModel::from(rows)));

    if newer {
        ui.set_welcome_title("A newer version is installed".into());
        ui.set_welcome_text(format!("Version {existing_version} is already on this PC.").into());
        ui.set_warning(format!("Setup {VERSION} won't replace a newer version. Uninstall it first if you really want to go back.").into());
        ui.set_blocked(true);
    } else if upgrading || repairing {
        ui.set_welcome_title(if upgrading { format!("Upgrade to {VERSION}").into() } else { format!("Repair {VERSION}").into() });
        ui.set_welcome_text(
            "Setup found an earlier version on this PC and will upgrade it in place. Your settings, auxiliary apps, drive mappings and remote access history are kept."
                .into(),
        );
        if found.service.running || found.trays > 0 {
            ui.set_warning(
                "Setup will stop the service and close the tray app first. Plex will be offline for about a minute and start again on its own afterwards."
                    .into(),
            );
        }
        if repairing {
            ui.set_welcome_text("This version is already installed. Setup will install it again over the top, keeping your settings.".into());
        }
    } else {
        ui.set_welcome_title(format!("Install Plex Media Server Service {VERSION}").into());
        ui.set_welcome_text(
            "Runs Plex Media Server as a Windows service, so it starts with the PC without anyone signing in, with a tray app to control it."
                .into(),
        );
        if plex.is_none() {
            ui.set_warning("Plex Media Server wasn't found. Install it first, then run Setup again (or carry on and set its location in Settings later).".into());
        }
    }
    if found.service.running {
        match detect::watching() {
            Some(0) => {
                ui.set_watching("Nobody is watching right now".into());
                ui.set_watching_tone(0);
            }
            Some(n) => {
                ui.set_watching(format!("{n} watching right now: their playback will stop during the upgrade").into());
                ui.set_watching_tone(1);
            }
            None => {}
        }
    }

    // ---- options
    let default_folder = found
        .product
        .as_ref()
        .map(|p| p.location.clone())
        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().contains("(x86)"))
        .unwrap_or_else(|| {
            let pf = std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")).unwrap_or_else(|_| r"C:\Program Files".into());
            format!(r"{pf}\Plex Service")
        });
    ui.set_folder(default_folder.trim_end_matches('\\').into());
    let account = detect::default_account(&found.service);
    ui.set_local_system(detect::is_local_system(&account));
    // Fill in the password remembered from last time, if it's for the same account.
    if let Some((saved_account, password)) = win::read_account_secret() {
        if detect::full_account_name(&saved_account).eq_ignore_ascii_case(&account) {
            ui.set_password(password.into());
        }
    }
    ui.set_account(account.into());
    ui.set_tray_signin(true);
    ui.set_start_menu(true);

    let steps: Vec<StepRow> = [
        "Closing the tray app",
        "Stopping the service and Plex",
        "Backing up your settings",
        if upgrading { "Replacing the old version" } else { "Installing" },
        "Starting the service and Plex",
        "Reopening the tray app",
    ]
    .iter()
    .map(|t| StepRow { text: (*t).into(), phase: 0, time: SharedString::default() })
    .collect();
    ui.set_steps(ModelRc::new(VecModel::from(steps)));
    ui.set_install_title(if upgrading { "Upgrading…".into() } else { "Installing…".into() });
    if !upgrading {
        ui.set_install_note(SharedString::default());
    }

    // ---- buttons
    let found_trays = found.trays;
    let installing = Rc::new(std::cell::Cell::new(false));

    let w = ui.as_weak();
    ui.on_cancel(move || {
        if let Some(w) = w.upgrade() {
            let _ = w.hide();
        }
        let _ = slint::quit_event_loop();
    });
    ui.on_start_drag(|| {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, SendMessageW};
        const WM_NCLBUTTONDOWN: u32 = 0x00A1;
        const HTCAPTION: usize = 2;
        let title = win::wide("Plex Media Server Service Setup");
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0);
            }
        }
    });
    let w = ui.as_weak();
    ui.on_minimise(move || {
        if let Some(w) = w.upgrade() {
            w.window().set_minimized(true);
        }
    });
    let w = ui.as_weak();
    ui.on_back(move || {
        if let Some(w) = w.upgrade() {
            w.set_page(0);
        }
    });
    let w = ui.as_weak();
    ui.on_browse(move || {
        if let Some(dir) = rfd::FileDialog::new().set_title("Install folder").pick_folder() {
            if let Some(w) = w.upgrade() {
                w.set_folder(dir.to_string_lossy().to_string().into());
            }
        }
    });
    let w = ui.as_weak();
    ui.on_open_log(move || {
        let _ = w;
        win::shell_open(&setup_log().to_string_lossy());
    });
    let w = ui.as_weak();
    ui.on_finish(move || {
        if let Some(w) = w.upgrade() {
            if w.get_success() && w.get_open_tray() && win::find_processes("PlexServiceTray").is_empty() {
                launch_tray(&w.get_folder());
            }
            let _ = w.hide();
        }
        let _ = slint::quit_event_loop();
    });

    let w = ui.as_weak();
    let busy = installing.clone();
    ui.on_next(move || {
        let Some(win_) = w.upgrade() else { return };
        match win_.get_page() {
            0 => win_.set_page(1),
            1 => {
                if busy.get() {
                    return;
                }
                let choices = Choices {
                    folder: win_.get_folder().to_string(),
                    account: win_.get_account().to_string(),
                    password: win_.get_password().to_string(),
                    tray_signin: win_.get_tray_signin(),
                    start_menu: win_.get_start_menu(),
                };
                if choices.folder.trim().is_empty() {
                    win_.set_options_error("Choose a folder to install into.".into());
                    return;
                }
                win_.set_options_error(SharedString::default());
                win_.set_checking(true);
                busy.set(true);
                let weak = w.clone();
                std::thread::spawn(move || {
                    let check = detect::check_logon(&choices.account, &choices.password);
                    let weak2 = weak.clone();
                    let _ = weak.upgrade_in_event_loop(move |w| {
                        w.set_checking(false);
                        match check {
                            Ok(()) => {
                                w.set_page(2);
                                w.set_progress(0.05);
                                std::thread::spawn(move || {
                                    run_install(Ui::Window(weak2), choices, found_trays, upgrading || repairing);
                                });
                            }
                            Err(e) => w.set_options_error(e.into()),
                        }
                    });
                });
                // The worker sets the page; `busy` stays set so Install can't be pressed twice.
            }
            _ => {}
        }
    });

    // Re-enable the Install button if the account check failed.
    let w = ui.as_weak();
    let busy = installing.clone();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), move || {
        if let Some(w) = w.upgrade() {
            if busy.get() && w.get_page() == 1 && !w.get_checking() {
                busy.set(false);
            }
        }
    });

    let w = ui.as_weak();
    ui.window().on_close_requested(move || {
        // Don't let the window close half-way through an install.
        match w.upgrade() {
            Some(w) if w.get_page() == 2 => slint::CloseRequestResponse::KeepWindowShown,
            _ => {
                let _ = slint::quit_event_loop();
                slint::CloseRequestResponse::HideWindow
            }
        }
    });

    if let Err(e) = ui.run() {
        log::error!("Setup window error: {e}");
    }
    drop(timer);
}

/// `Setup.exe --quiet`: upgrade the installed version without any window, keeping its folder,
/// options and service account. Run by the service for automatic updates. Returns the exit code.
fn quiet_upgrade() -> i32 {
    let Some(product) = detect::installed_product() else {
        log::error!("Quiet upgrade: no earlier version is installed.");
        return 2;
    };
    if detect::compare_versions(&product.version, VERSION) != std::cmp::Ordering::Less {
        log::info!("Quiet upgrade: {} is installed already, nothing to do.", product.version);
        return 0;
    }
    let service = detect::service_info();
    let account = detect::default_account(&service);
    let password = if detect::is_local_system(&account) {
        String::new()
    } else {
        match win::read_account_secret() {
            Some((saved, password)) if detect::full_account_name(&saved).eq_ignore_ascii_case(&account) => password,
            _ => {
                log::error!(
                    "Quiet upgrade: the password for {account} isn't stored. Run Setup by hand once so automatic updates can work."
                );
                return 3;
            }
        }
    };
    if let Err(e) = detect::check_logon(&account, &password) {
        log::error!("Quiet upgrade: the stored password for {account} didn't work: {e}");
        return 4;
    }
    let tray_signin = win::reg_get_string(
        win::Hive::CurrentUser,
        r"Software\Microsoft\Windows\CurrentVersion\Run",
        "PlexServiceTray",
    )
    .is_some();
    let start_menu =
        win::reg_get_dword(win::Hive::LocalMachine, r"Software\Plex Service", "StartMenuShortcut").is_some();
    let folder = if product.location.trim().is_empty() {
        let pf = std::env::var("ProgramW6432").unwrap_or_else(|_| r"C:\Program Files".into());
        format!(r"{pf}\Plex Service")
    } else {
        product.location.trim_end_matches('\\').to_string()
    };
    log::info!("Quiet upgrade: {} → {VERSION} in {folder}, service account {account}.", product.version);
    let choices = Choices { folder, account, password, tray_signin, start_menu };
    let trays = detect::tray_count();
    if run_install(Ui::Quiet, choices, trays, true) {
        log::info!("Quiet upgrade finished.");
        0
    } else {
        log::error!("Quiet upgrade failed; Windows Installer put the old version back.");
        1
    }
}
