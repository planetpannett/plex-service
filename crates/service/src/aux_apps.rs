//! Auxiliary applications started alongside Plex (Tautulli and so on).

use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pms_common::{AuxStatus, AuxiliaryApplication};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RESTART_AFTER: Duration = Duration::from_secs(5);

struct AuxProc {
    cfg: AuxiliaryApplication,
    child: Option<Child>,
    /// Stopped on purpose: don't restart.
    stopped: bool,
    restart_at: Option<Instant>,
}

impl AuxProc {
    fn start(&mut self) {
        self.stopped = false;
        self.restart_at = None;
        if self.child.is_some() {
            return;
        }
        let path = self.cfg.file_path.trim();
        if path.is_empty() || !std::path::Path::new(path).exists() {
            log::warn!("{}: '{}' wasn't found, not starting it.", self.cfg.name, path);
            return;
        }
        log::info!("Starting {}.", self.cfg.name);
        let mut cmd = Command::new(path);
        let wf = self.cfg.working_folder.trim();
        if !wf.is_empty() && std::path::Path::new(wf).is_dir() {
            cmd.current_dir(wf);
        } else if let Some(dir) = std::path::Path::new(path).parent() {
            cmd.current_dir(dir);
        }
        let args = self.cfg.argument.trim();
        if !args.is_empty() {
            // Passed exactly as typed, like 1.x did.
            cmd.raw_arg(args);
        }
        cmd.creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null());
        if self.cfg.log_output {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
        match cmd.spawn() {
            Ok(mut child) => {
                if self.cfg.log_output {
                    let name = self.cfg.name.clone();
                    if let Some(out) = child.stdout.take() {
                        let n = name.clone();
                        std::thread::spawn(move || {
                            for line in BufReader::new(out).lines().map_while(Result::ok) {
                                if !line.trim().is_empty() {
                                    log::debug!("{n}: {line}");
                                }
                            }
                        });
                    }
                    if let Some(err) = child.stderr.take() {
                        std::thread::spawn(move || {
                            for line in BufReader::new(err).lines().map_while(Result::ok) {
                                if !line.trim().is_empty() {
                                    log::debug!("{name}: {line}");
                                }
                            }
                        });
                    }
                }
                log::info!("{} started.", self.cfg.name);
                self.child = Some(child);
            }
            Err(e) => log::warn!("{} failed to start: {e}", self.cfg.name),
        }
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.restart_at = None;
        if let Some(mut child) = self.child.take() {
            log::info!("Stopping {}.", self.cfg.name);
            let pid = child.id();
            // Ask nicely first, if it has a window.
            if pms_common::win::post_close_to_windows(pid) > 0 {
                let until = Instant::now() + Duration::from_secs(5);
                while Instant::now() < until {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn poll(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                self.child = None;
                if self.cfg.keep_alive && !self.stopped {
                    log::warn!(
                        "{} has stopped ({}), restarting it in {} seconds.",
                        self.cfg.name,
                        status,
                        RESTART_AFTER.as_secs()
                    );
                    self.restart_at = Some(Instant::now() + RESTART_AFTER);
                } else {
                    log::info!("{} has finished.", self.cfg.name);
                }
            }
        }
        if let Some(at) = self.restart_at {
            if Instant::now() >= at && !self.stopped {
                self.restart_at = None;
                self.start();
            }
        }
    }
}

#[derive(Default)]
pub struct AuxManager {
    apps: Vec<AuxProc>,
}

impl AuxManager {
    /// Start every app (stopping any already running first).
    pub fn start_all(&mut self, cfgs: &[AuxiliaryApplication]) {
        self.stop_all();
        self.apps = cfgs
            .iter()
            .map(|c| AuxProc { cfg: c.clone(), child: None, stopped: false, restart_at: None })
            .collect();
        for app in &mut self.apps {
            app.start();
        }
    }

    pub fn stop_all(&mut self) {
        for app in &mut self.apps {
            app.stop();
        }
    }

    /// Settings changed while Plex is running: restart only the apps that changed.
    pub fn sync(&mut self, cfgs: &[AuxiliaryApplication], plex_running: bool) {
        let mut old = std::mem::take(&mut self.apps);
        let mut next = Vec::new();
        for cfg in cfgs {
            if let Some(pos) = old.iter().position(|a| &a.cfg == cfg) {
                next.push(old.remove(pos));
            } else {
                let mut app = AuxProc { cfg: cfg.clone(), child: None, stopped: false, restart_at: None };
                if plex_running {
                    app.start();
                }
                next.push(app);
            }
        }
        for mut gone in old {
            gone.stop();
        }
        self.apps = next;
    }

    pub fn start_one(&mut self, name: &str) {
        if let Some(app) = self.apps.iter_mut().find(|a| a.cfg.name == name) {
            app.start();
        }
    }

    pub fn stop_one(&mut self, name: &str) {
        if let Some(app) = self.apps.iter_mut().find(|a| a.cfg.name == name) {
            app.stop();
        }
    }

    pub fn poll(&mut self) {
        for app in &mut self.apps {
            app.poll();
        }
    }

    /// Status for the tray; apps in the settings that aren't loaded yet show as stopped.
    pub fn statuses(&self, cfgs: &[AuxiliaryApplication]) -> Vec<AuxStatus> {
        cfgs.iter()
            .map(|c| AuxStatus {
                name: c.name.clone(),
                running: self
                    .apps
                    .iter()
                    .any(|a| a.cfg.name == c.name && a.child.is_some()),
                url: c.url.clone(),
            })
            .collect()
    }
}

impl Drop for AuxManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}
