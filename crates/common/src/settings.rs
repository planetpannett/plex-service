//! Service settings, stored as Settings.json in the service account's
//! %LOCALAPPDATA%\Plex Service folder.
//!
//! The field names and layout match the 1.x (C#) Settings.json exactly, so an upgrade
//! keeps every setting. Fields that are missing, null or the wrong type fall back to
//! their defaults instead of making the whole file unreadable.

use serde::{Deserialize, Deserializer, Serialize};

use crate::model::EventKind;

/// Missing or `null` → the type's default.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct AuxiliaryApplication {
    #[serde(deserialize_with = "null_default")]
    pub name: String,
    #[serde(deserialize_with = "null_default")]
    pub file_path: String,
    #[serde(deserialize_with = "null_default")]
    pub working_folder: String,
    #[serde(deserialize_with = "null_default")]
    pub argument: String,
    #[serde(default = "default_true")]
    pub keep_alive: bool,
    #[serde(default = "default_true")]
    pub log_output: bool,
    #[serde(deserialize_with = "null_default")]
    pub url: String,
}

impl Default for AuxiliaryApplication {
    fn default() -> Self {
        Self {
            name: String::new(),
            file_path: String::new(),
            working_folder: String::new(),
            argument: String::new(),
            keep_alive: true,
            log_output: true,
            url: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct DriveMap {
    #[serde(deserialize_with = "null_default")]
    pub share_name: String,
    #[serde(deserialize_with = "null_default")]
    pub drive_letter: String,
}

impl DriveMap {
    /// "Z:" from "Z", "z:", "Z:\" and so on. None when there's no letter.
    pub fn drive(&self) -> Option<String> {
        self.drive_letter
            .trim()
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| format!("{}:", c.to_ascii_uppercase()))
    }
}

/// New in 2.0: the Optimise section.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct OptimiseSettings {
    /// Weekly quick optimise and clean-up.
    pub schedule_enabled: bool,
    /// 0 = Sunday … 6 = Saturday.
    pub schedule_day: i32,
    /// "HH:MM", local time.
    #[serde(deserialize_with = "null_default")]
    pub schedule_time: String,
    /// Add a deep clean (Plex stopped) to the first scheduled run each month.
    pub monthly_deep_clean: bool,
    /// Scheduled clean-up also clears the photo/artwork cache.
    pub clear_photo_cache: bool,
    /// Database backups to keep (taken before every deep clean).
    pub backups_to_keep: i32,
    /// Back up the database before a deep clean.
    pub backup_enabled: bool,
    /// Where backups go. Empty = the service's own folder ("…\Plex Service\Database Backups").
    #[serde(deserialize_with = "null_default")]
    pub backup_folder: String,
}

impl Default for OptimiseSettings {
    fn default() -> Self {
        Self {
            schedule_enabled: true,
            schedule_day: 0,
            schedule_time: "04:00".into(),
            monthly_deep_clean: false,
            clear_photo_cache: false,
            backups_to_keep: 3,
            backup_enabled: true,
            backup_folder: String::new(),
        }
    }
}

impl OptimiseSettings {
    /// (hour, minute), falling back to 04:00.
    pub fn time(&self) -> (u32, u32) {
        let mut parts = self.schedule_time.trim().split(':');
        let h = parts.next().and_then(|p| p.trim().parse::<u32>().ok());
        let m = parts.next().and_then(|p| p.trim().parse::<u32>().ok()).unwrap_or(0);
        match h {
            Some(h) if h < 24 && m < 60 => (h, m),
            _ => (4, 0),
        }
    }
}

/// New in 2.0.2: where each kind of notification goes, and the Home Assistant (MQTT) connection.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct NotificationSettings {
    /// Send notifications to Home Assistant through an MQTT broker.
    pub mqtt_enabled: bool,
    #[serde(deserialize_with = "null_default")]
    pub mqtt_host: String,
    pub mqtt_port: i32,
    #[serde(deserialize_with = "null_default")]
    pub mqtt_username: String,
    #[serde(deserialize_with = "null_default")]
    pub mqtt_password: String,
    /// Each kind: shown on this PC (the tray app) and/or sent to Home Assistant.
    pub plex_pc: bool,
    pub plex_ha: bool,
    pub remote_pc: bool,
    pub remote_ha: bool,
    pub weekly_pc: bool,
    pub weekly_ha: bool,
    pub folders_pc: bool,
    pub folders_ha: bool,
    pub optimise_pc: bool,
    pub optimise_ha: bool,
    pub updates_pc: bool,
    pub updates_ha: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            mqtt_enabled: false,
            mqtt_host: String::new(),
            mqtt_port: 1883,
            mqtt_username: String::new(),
            mqtt_password: String::new(),
            plex_pc: true,
            plex_ha: true,
            remote_pc: true,
            remote_ha: true,
            weekly_pc: false,
            weekly_ha: true,
            folders_pc: true,
            folders_ha: true,
            optimise_pc: true,
            optimise_ha: false,
            updates_pc: true,
            updates_ha: false,
        }
    }
}

impl NotificationSettings {
    /// (show on this PC, send to Home Assistant) for one kind of event.
    pub fn route(&self, kind: EventKind) -> (bool, bool) {
        let ha = self.mqtt_enabled;
        match kind {
            EventKind::Plex => (self.plex_pc, ha && self.plex_ha),
            EventKind::RemoteAccess => (self.remote_pc, ha && self.remote_ha),
            EventKind::Weekly => (self.weekly_pc, ha && self.weekly_ha),
            EventKind::Folders => (self.folders_pc, ha && self.folders_ha),
            EventKind::Optimise => (self.optimise_pc, ha && self.optimise_ha),
            EventKind::Update => (self.updates_pc, ha && self.updates_ha),
            EventKind::Test => (false, ha),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    #[serde(deserialize_with = "null_default")]
    pub auxiliary_applications: Vec<AuxiliaryApplication>,
    #[serde(deserialize_with = "null_default")]
    pub drive_maps: Vec<DriveMap>,
    /// Seconds between Plex stopping and being started again.
    pub restart_delay: i32,
    /// Restart Plex if it stops by itself.
    pub auto_restart: bool,
    pub auto_remount: bool,
    pub auto_remount_count: i32,
    pub auto_remount_delay: i32,
    pub start_plex_on_mount_fail: bool,
    /// Restart Plex when it stops answering.
    pub health_check_enabled: bool,
    pub remote_access_monitor_enabled: bool,
    pub remote_access_check_interval_seconds: i32,
    pub remote_access_retry_enabled: bool,
    pub remote_access_retry_after_minutes: i32,
    pub remote_access_restart_enabled: bool,
    pub remote_access_notify: bool,
    /// Days of remote access drops to keep (31, 90 or 365).
    pub remote_history_days: i32,
    /// Show drops less than this many minutes apart as one (0 = never).
    pub remote_access_merge_minutes: i32,
    /// At start-up, wait for every library folder (e.g. on a NAS) to be reachable before starting Plex.
    pub wait_for_libraries: bool,
    /// Longest wait, in minutes, before starting Plex anyway.
    pub wait_for_libraries_minutes: i32,
    /// Install Plex updates automatically at the maintenance time, when nobody is watching.
    pub plex_update_auto: bool,
    /// New in 2.0.2: restart Plex when it's running but stuck (very slow, or a stuck transcoder).
    pub watchdog_enabled: bool,
    /// Restart after Plex has answered very slowly for this many minutes.
    pub watchdog_slow_minutes: i32,
    /// Restart after the transcoder has used lots of CPU with nobody watching for this many minutes.
    pub watchdog_transcoder_minutes: i32,
    /// Wait for streams to finish before a watchdog restart.
    pub watchdog_wait_for_viewers: bool,
    /// Install new versions of this app from GitHub at the maintenance time, when nobody is watching.
    pub app_update_auto: bool,
    /// Send a summary of the week's remote access every Monday morning.
    pub remote_weekly_summary: bool,
    pub notifications: NotificationSettings,
    /// Full path to "Plex Media Server.exe", if the user picked one.
    #[serde(deserialize_with = "null_default")]
    pub user_defined_install_location: String,
    pub optimise: OptimiseSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auxiliary_applications: Vec::new(),
            drive_maps: Vec::new(),
            restart_delay: 5,
            auto_restart: false,
            auto_remount: true,
            auto_remount_count: 5,
            auto_remount_delay: 5,
            start_plex_on_mount_fail: true,
            health_check_enabled: true,
            remote_access_monitor_enabled: true,
            remote_access_check_interval_seconds: 60,
            remote_access_retry_enabled: true,
            remote_access_retry_after_minutes: 5,
            remote_access_restart_enabled: true,
            remote_access_notify: true,
            remote_history_days: 31,
            remote_access_merge_minutes: 5,
            wait_for_libraries: true,
            wait_for_libraries_minutes: 5,
            plex_update_auto: false,
            watchdog_enabled: true,
            watchdog_slow_minutes: 5,
            watchdog_transcoder_minutes: 10,
            watchdog_wait_for_viewers: true,
            app_update_auto: false,
            remote_weekly_summary: true,
            notifications: NotificationSettings::default(),
            user_defined_install_location: String::new(),
            optimise: OptimiseSettings::default(),
        }
    }
}

impl Settings {
    /// Parse Settings.json. A field with the wrong type only resets that section, not everything.
    pub fn from_json(text: &str) -> Result<Settings, String> {
        let text = text.trim_start_matches('\u{feff}');
        match serde_json::from_str::<Settings>(text) {
            Ok(s) => Ok(s.sanitised()),
            Err(strict_err) => {
                // Fall back to reading field by field.
                let value: serde_json::Value =
                    serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
                let obj = value
                    .as_object()
                    .ok_or_else(|| format!("unexpected content: {strict_err}"))?;
                let mut merged = serde_json::to_value(Settings::default())
                    .map_err(|e| e.to_string())?;
                if let Some(target) = merged.as_object_mut() {
                    for (key, val) in obj {
                        let mut trial = target.clone();
                        trial.insert(key.clone(), val.clone());
                        if serde_json::from_value::<Settings>(serde_json::Value::Object(trial)).is_ok() {
                            target.insert(key.clone(), val.clone());
                        } else {
                            log::warn!("Settings.json: ignoring unreadable value for {key}");
                        }
                    }
                }
                serde_json::from_value::<Settings>(merged)
                    .map(|s| s.sanitised())
                    .map_err(|e| e.to_string())
            }
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }

    /// Keep numbers in sensible ranges.
    pub fn sanitised(mut self) -> Settings {
        self.restart_delay = self.restart_delay.clamp(0, 600);
        self.auto_remount_count = self.auto_remount_count.clamp(1, 100);
        self.auto_remount_delay = self.auto_remount_delay.clamp(0, 600);
        self.remote_access_check_interval_seconds =
            self.remote_access_check_interval_seconds.clamp(30, 3600);
        self.remote_access_retry_after_minutes = self.remote_access_retry_after_minutes.clamp(1, 1440);
        self.wait_for_libraries_minutes = self.wait_for_libraries_minutes.clamp(1, 60);
        self.remote_history_days = self.remote_history_days.clamp(7, 365);
        self.remote_access_merge_minutes = self.remote_access_merge_minutes.clamp(0, 60);
        self.watchdog_slow_minutes = self.watchdog_slow_minutes.clamp(1, 120);
        self.watchdog_transcoder_minutes = self.watchdog_transcoder_minutes.clamp(2, 240);
        self.notifications.mqtt_port = if (1..=65535).contains(&self.notifications.mqtt_port) {
            self.notifications.mqtt_port
        } else {
            1883
        };
        self.notifications.mqtt_host = self.notifications.mqtt_host.trim().to_string();
        self.notifications.mqtt_username = self.notifications.mqtt_username.trim().to_string();
        self.optimise.schedule_day = self.optimise.schedule_day.clamp(0, 6);
        self.optimise.backups_to_keep = self.optimise.backups_to_keep.clamp(1, 20);
        self.optimise.backup_folder = self.optimise.backup_folder.trim().trim_end_matches('\\').to_string();
        let (h, m) = self.optimise.time();
        self.optimise.schedule_time = format!("{h:02}:{m:02}");
        self.auxiliary_applications.retain(|a| !a.name.trim().is_empty() || !a.file_path.trim().is_empty());
        self.drive_maps.retain(|d| !d.share_name.trim().is_empty() || !d.drive_letter.trim().is_empty());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_1_2_8_file() {
        let json = r#"{
          "AuxiliaryApplications": [ { "Name": "Tautulli", "FilePath": "C:\\t.exe", "WorkingFolder": null,
              "Argument": null, "KeepAlive": true, "LogOutput": false, "Url": "http://localhost:8181" } ],
          "DriveMaps": [ { "ShareName": "\\\\nas\\media", "DriveLetter": "M" } ],
          "ServerPort": 8787, "RestartDelay": 5, "AutoRestart": true, "AutoRemount": true,
          "AutoRemountCount": 5, "AutoRemountDelay": 5, "StartPlexOnMountFail": true,
          "HealthCheckEnabled": true, "RemoteAccessMonitorEnabled": true,
          "RemoteAccessCheckIntervalSeconds": 60, "RemoteAccessRetryEnabled": true,
          "RemoteAccessRetryAfterMinutes": 5, "RemoteAccessRestartEnabled": true,
          "RemoteAccessNotify": true, "UserDefinedInstallLocation": null }"#;
        let s = Settings::from_json(json).unwrap();
        assert_eq!(s.auxiliary_applications.len(), 1);
        assert_eq!(s.auxiliary_applications[0].working_folder, "");
        assert!(!s.auxiliary_applications[0].log_output);
        assert_eq!(s.drive_maps[0].drive().as_deref(), Some("M:"));
        assert!(s.auto_restart);
        assert_eq!(s.optimise.schedule_time, "04:00");
    }

    #[test]
    fn bad_field_only_resets_that_field() {
        let s = Settings::from_json(r#"{ "RestartDelay": "ten", "AutoRestart": true }"#).unwrap();
        assert_eq!(s.restart_delay, 5);
        assert!(s.auto_restart);
    }
}
