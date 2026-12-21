//! Plex Media Server Service 2.0.
//!
//! Run by Windows as the "PlexService" service. For testing, `PlexService.exe --console`
//! runs the same thing in a console window until Enter is pressed.


// Shared with the tray app: finding and downloading a newer release on GitHub.
#[allow(dead_code)]
#[path = "../../tray/src/app_update.rs"]
mod app_update;
mod aux_apps;
mod state;
mod drives;
mod monitor;
mod mqtt;
mod notify;
mod optimise;
mod pipe;
mod plex;
mod plexapi;
mod updater;

use std::ffi::OsString;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use pms_common::{win, SERVICE_NAME, VERSION};
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

use crate::state::Core;
use crate::plex::PlexCmd;

pub const LOG_PREFIX: &str = "PlexService";

/// Everything that runs while the service is up.
struct Running {
    core: Arc<Core>,
    plex_thread: Option<std::thread::JoinHandle<()>>,
    _tray_exit_event: Option<win::OwnedHandle>,
}

fn start_everything(console: bool) -> Running {
    let data_dir = win::service_data_dir();
    pms_common::logger::init(&data_dir, LOG_PREFIX, 30, console);
    log::info!("Plex Media Server Service {VERSION} starting.");
    log::info!("Settings and logs: {}", data_dir.display());

    let core = Core::new(data_dir);

    let (notify_tx, notify_rx) = mpsc::channel();
    core.set_notify_sender(notify_tx);
    notify::spawn(core.clone(), notify_rx);
    updater::note_start(&core);

    let (plex_tx, plex_rx) = mpsc::channel();
    core.set_plex_sender(plex_tx);
    let plex_thread = plex::Supervisor::spawn(core.clone(), plex_rx);

    let (mon_tx, mon_rx) = mpsc::channel();
    core.set_monitor_sender(mon_tx);
    monitor::Monitor::spawn(core.clone(), mon_rx);

    optimise::spawn_scheduler(core.clone());
    pipe::spawn(core.clone());

    // Lets Setup ask every user's tray app to close before an upgrade.
    let tray_exit_event = win::create_tray_exit_event();
    if let Some(ev) = &tray_exit_event {
        win::set_event(ev, false);
    }

    core.send_plex(PlexCmd::Start);
    log::info!("Plex Media Server Service started.");
    Running { core, plex_thread: Some(plex_thread), _tray_exit_event: tray_exit_event }
}

/// Stop Plex cleanly. `progress` is called every few seconds while waiting.
fn stop_everything(mut running: Running, mut progress: impl FnMut()) {
    log::info!("Plex Media Server Service stopping.");
    // Tell Home Assistant the service is going away.
    if running.core.settings().notifications.mqtt_enabled
        && running.core.send_notify(notify::NotifyMsg::Stop)
    {
        std::thread::sleep(Duration::from_millis(1500));
    }
    let (tx, rx) = mpsc::channel();
    if running.core.send_plex(PlexCmd::Shutdown { done: tx }) {
        // Plex gets 20 s to close by itself, plus time for helpers and auxiliary apps.
        for _ in 0..12 {
            if rx.recv_timeout(Duration::from_secs(5)).is_ok() {
                break;
            }
            progress();
        }
    }
    if let Some(t) = running.plex_thread.take() {
        let _ = t.join();
    }
    log::info!("Plex Media Server Service stopped.");
    log::logger().flush();
}

// ---------------------------------------------------------------- Windows service

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run_service() {
        log::error!("Service error: {e}");
    }
}

fn run_service() -> windows_service::Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handler = move |control| -> ServiceControlHandlerResult {
        match control {
            // Pre-shutdown comes before Windows starts closing programs, so Plex can close properly.
            ServiceControl::Stop | ServiceControl::Preshutdown | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };
    let status = service_control_handler::register(SERVICE_NAME, handler)?;

    let set = |state: ServiceState, checkpoint: u32, wait: Duration| {
        let accepted = if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN
        } else {
            ServiceControlAccept::empty()
        };
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accepted,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint,
            wait_hint: wait,
            process_id: None,
        })
    };

    set(ServiceState::StartPending, 1, Duration::from_secs(10))?;
    let running = start_everything(false);
    set(ServiceState::Running, 0, Duration::default())?;

    let _ = stop_rx.recv();

    let mut checkpoint = 1;
    let _ = set(ServiceState::StopPending, checkpoint, Duration::from_secs(15));
    stop_everything(running, || {
        checkpoint += 1;
        let _ = set(ServiceState::StopPending, checkpoint, Duration::from_secs(15));
    });
    set(ServiceState::Stopped, 0, Duration::default())?;
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Run by the installer when the app is removed: forget the stored account password.
    if args.iter().any(|a| a.eq_ignore_ascii_case("--uninstall-cleanup")) {
        let _ = win::delete_account_secret();
        return;
    }
    if args.iter().any(|a| a.eq_ignore_ascii_case("--console")) {
        let running = start_everything(true);
        println!("Running. Press Enter to stop.");
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        stop_everything(running, || println!("Waiting for Plex to close…"));
        return;
    }
    if let Err(e) = service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        eprintln!(
            "This is the Plex Media Server service and is started by Windows.\n\
             To test it in a window, run: PlexService.exe --console\n({e})"
        );
    }
}
