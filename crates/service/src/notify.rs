//! Notifications to Home Assistant, through an MQTT broker (e.g. the Mosquitto add-on).
//!
//! Home Assistant finds a "Plex Media Server Service" device by MQTT discovery, with:
//!  - an event entity, "Notification", fired for every notification sent there
//!    (event types: plex, remote_access, weekly_summary, library_folders, optimise, update, test),
//!    with `title` and `message` attributes, ready for an automation that pushes to a phone;
//!  - "Plex running" and "Remote access" binary sensors and a "Watching" sensor.
//!
//! Each send is a short connection (connect, publish, disconnect), so nothing is left open.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Local;
use pms_common::{EventKind, NotificationSettings, PlexState, RemoteState, VERSION};
use serde_json::json;

use crate::mqtt::{self, Broker, Message};
use crate::state::{lock, Core};

const DISCOVERY_PREFIX: &str = "homeassistant";
const STATE_EVERY: Duration = Duration::from_secs(5 * 60);
const TICK: Duration = Duration::from_secs(30);

pub enum NotifyMsg {
    Event { kind: EventKind, title: String, body: String },
    SettingsChanged,
    /// The service is stopping: mark the device unavailable.
    Stop,
}

/// "PLEX-SERVER" → "plex_server"
fn host_slug() -> String {
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "pc".into());
    let slug: String = host
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' })
        .collect();
    if slug.is_empty() { "pc".into() } else { slug }
}

fn base_topic() -> String {
    format!("plexservice/{}", host_slug())
}

fn broker(ns: &NotificationSettings) -> Broker {
    Broker {
        host: ns.mqtt_host.trim().to_string(),
        port: ns.mqtt_port.clamp(1, 65535) as u16,
        username: ns.mqtt_username.trim().to_string(),
        password: ns.mqtt_password.clone(),
    }
}

fn client_id() -> String {
    format!("plex-service-{}", host_slug())
}

/// Retained discovery messages, so Home Assistant creates the device and its entities.
fn discovery() -> Vec<Message> {
    let host = host_slug();
    let base = base_topic();
    let device = json!({
        "identifiers": [format!("plex_media_server_service_{host}")],
        "name": "Plex Media Server Service",
        "manufacturer": "Plex Media Server Service",
        "model": format!("Windows service on {}", std::env::var("COMPUTERNAME").unwrap_or_default()),
        "sw_version": VERSION,
    });
    let availability = format!("{base}/availability");
    let event_types: Vec<&str> = EventKind::ALL.iter().map(|k| k.key()).collect();
    let configs = [
        (
            "event",
            "notification",
            json!({
                "name": "Notification",
                "unique_id": format!("pms_{host}_notification"),
                "state_topic": format!("{base}/event"),
                "event_types": event_types,
                "icon": "mdi:plex",
                "availability_topic": availability,
                "device": device,
            }),
        ),
        (
            "binary_sensor",
            "plex_running",
            json!({
                "name": "Plex running",
                "unique_id": format!("pms_{host}_plex_running"),
                "state_topic": format!("{base}/state"),
                "value_template": "{{ 'ON' if value_json.plex == 'Running' else 'OFF' }}",
                "device_class": "running",
                "availability_topic": availability,
                "device": device,
            }),
        ),
        (
            "binary_sensor",
            "remote_access",
            json!({
                "name": "Remote access",
                "unique_id": format!("pms_{host}_remote_access"),
                "state_topic": format!("{base}/state"),
                "value_template": "{{ 'ON' if value_json.remote == 'Reachable' else 'OFF' }}",
                "device_class": "connectivity",
                "availability_topic": availability,
                "device": device,
            }),
        ),
        (
            "sensor",
            "watching",
            json!({
                "name": "Watching",
                "unique_id": format!("pms_{host}_watching"),
                "state_topic": format!("{base}/state"),
                "value_template": "{{ value_json.watching }}",
                "state_class": "measurement",
                "icon": "mdi:play-circle",
                "availability_topic": availability,
                "device": device,
            }),
        ),
    ];
    configs
        .iter()
        .map(|(component, object, config)| {
            Message::new(
                format!("{DISCOVERY_PREFIX}/{component}/pms_{host}/{object}/config"),
                config.to_string(),
                true,
            )
        })
        .collect()
}

fn availability(online: bool) -> Message {
    Message::new(format!("{}/availability", base_topic()), if online { "online" } else { "offline" }, true)
}

fn state_message(core: &Core) -> (Message, String) {
    let s = lock(&core.shared);
    let plex = match s.plex {
        PlexState::Running => "Running",
        PlexState::Updating => "Updating",
        PlexState::Stopped => "Stopped",
        PlexState::Starting => "Starting",
        PlexState::Stopping => "Stopping",
    };
    let remote = match s.remote.state {
        RemoteState::Reachable => "Reachable",
        other => other.describe(),
    };
    let payload = json!({
        "plex": plex,
        "remote": remote,
        "watching": s.watching.unwrap_or(0),
        "plex_version": s.plex_version,
    })
    .to_string();
    (Message::new(format!("{}/state", base_topic()), payload.clone(), true), payload)
}

fn event_message(kind: EventKind, title: &str, body: &str) -> Message {
    let payload = json!({ "event_type": kind.key(), "title": title, "message": body }).to_string();
    Message::new(format!("{}/event", base_topic()), payload, false)
}

/// Send a test notification with settings that may not be saved yet (the Send test button).
pub fn test(core: &Core, ns: &NotificationSettings) -> Result<String, String> {
    let mut msgs = discovery();
    msgs.push(availability(true));
    msgs.push(state_message(core).0);
    msgs.push(event_message(
        EventKind::Test,
        "Test from Plex Media Server Service",
        &format!("Sent from {} at {}.", std::env::var("COMPUTERNAME").unwrap_or_default(), Local::now().format("%H:%M")),
    ));
    match mqtt::publish(&broker(ns), &client_id(), &msgs) {
        Ok(()) => {
            log::info!("Home Assistant: test notification sent to {}:{}.", ns.mqtt_host.trim(), ns.mqtt_port);
            Ok("Sent. Look for the Plex Media Server Service device in Home Assistant (Settings › Devices).".into())
        }
        Err(e) => {
            log::warn!("Home Assistant: test failed: {e}");
            Err(format!("Couldn't send: {e}."))
        }
    }
}

pub fn spawn(core: Arc<Core>, rx: Receiver<NotifyMsg>) {
    std::thread::Builder::new()
        .name("notify".into())
        .spawn(move || run(core, rx))
        .expect("couldn't start the notification thread");
}

struct Sender {
    discovered: bool,
    last_state: String,
    last_state_at: Option<Instant>,
    failures: u32,
}

impl Sender {
    fn send(&mut self, core: &Core, ns: &NotificationSettings, mut msgs: Vec<Message>) {
        if !self.discovered {
            let mut all = discovery();
            all.append(&mut msgs);
            msgs = all;
        }
        msgs.insert(0, availability(true));
        match mqtt::publish(&broker(ns), &client_id(), &msgs) {
            Ok(()) => {
                if self.failures > 0 {
                    log::info!("Home Assistant: connected to the MQTT broker again.");
                }
                self.discovered = true;
                self.failures = 0;
                let text = format!("Connected · sent {}", Local::now().format("%H:%M"));
                core.update_shared(|s| {
                    s.mqtt_status = text;
                    s.mqtt_ok = Some(true);
                });
            }
            Err(e) => {
                self.failures += 1;
                // Log the first failure, then only now and then.
                if self.failures == 1 || self.failures % 20 == 0 {
                    log::warn!("Home Assistant: couldn't send to the MQTT broker: {e}");
                }
                core.update_shared(|s| {
                    s.mqtt_status = format!("Couldn't connect: {e}");
                    s.mqtt_ok = Some(false);
                });
            }
        }
    }
}

fn run(core: Arc<Core>, rx: Receiver<NotifyMsg>) {
    let mut sender = Sender { discovered: false, last_state: String::new(), last_state_at: None, failures: 0 };
    loop {
        let msg = rx.recv_timeout(TICK);
        let ns = core.settings().notifications;
        if !ns.mqtt_enabled || ns.mqtt_host.trim().is_empty() {
            core.update_shared(|s| {
                s.mqtt_status.clear();
                s.mqtt_ok = None;
            });
            sender.discovered = false;
            match msg {
                Err(RecvTimeoutError::Disconnected) | Ok(NotifyMsg::Stop) => return,
                _ => continue,
            }
        }
        match msg {
            Ok(NotifyMsg::Event { kind, title, body }) => {
                let (state, text) = state_message(&core);
                sender.last_state = text;
                sender.last_state_at = Some(Instant::now());
                sender.send(&core, &ns, vec![state, event_message(kind, &title, &body)]);
            }
            Ok(NotifyMsg::SettingsChanged) => {
                sender.discovered = false;
                sender.last_state.clear();
            }
            Ok(NotifyMsg::Stop) => {
                let mut msgs = vec![state_message(&core).0];
                msgs.push(availability(false));
                let _ = mqtt::publish(&broker(&ns), &client_id(), &msgs);
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Keep the sensors current: on any change, and every few minutes anyway.
        let (state, text) = state_message(&core);
        let stale = sender.last_state_at.map(|t| t.elapsed() >= STATE_EVERY).unwrap_or(true);
        // After a failure, wait a few minutes before trying again.
        let backing_off = sender.failures > 0 && !stale;
        if (text != sender.last_state || stale || !sender.discovered) && !backing_off {
            sender.last_state = text;
            sender.last_state_at = Some(Instant::now());
            sender.send(&core, &ns, vec![state]);
        }
    }
}
