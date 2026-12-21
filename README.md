# Plex Media Server Service 2.0.2

<p align="center"><img src="assets/logo.png" alt="Plex Media Server Service logo" width="128"></p>

Runs Plex Media Server as a Windows service, so it starts with the PC without anyone signing in, with a tray app to control it. Written in Rust, based on [cjmurph/PmsService](https://github.com/cjmurph/PmsService).

<p align="center"><img src="docs/screenshots/flyout.png" alt="Tray flyout with an update available" width="380"></p>

| General | Notifications |
| --- | --- |
| ![General: watchdog, updates and diagnostics](docs/screenshots/general.png) | ![Notifications with Home Assistant](docs/screenshots/notifications.png) |
| **Remote access** | **Optimise** |
| ![Remote access: tagged drops and weekly summary](docs/screenshots/remote.png) | ![Optimise: database health](docs/screenshots/optimise.png) |
| **Restore preview** | **Setup** |
| ![Restore preview](docs/screenshots/restore.png) | ![Setup](docs/screenshots/setup.png) |

## Build

Double-click **build.bat**. It needs:

- **Rust** from <https://rustup.rs>, using the default MSVC toolchain.
- **Visual Studio** with *Desktop development with C++*, for the linker and the icon compiler.
- **WiX Toolset v3**, which makes the Windows Installer package packed inside Setup.

When it finishes, `dist\` contains:

- `PlexMediaServerService-2.0.2-Setup.exe`: the installer
- `PlexMediaServerService-2.0.2.msi`: the same install with plain Windows Installer screens

To release a new version, change `version` in `Cargo.toml` and run build.bat again. GitHub builds the installer on every push (under the run's *Artifacts*) and attaches it to a release when you publish one.

## Installer

- A step-by-step wizard: Welcome, Options, Install, Finish.
- **Upgrades:** finds 1.x or an earlier 2.x, closes every user's tray app, stops the service so Plex closes properly, backs up the settings, and installs the new version in one step. If anything fails, Windows puts the old version back and Setup starts it again. Settings are kept.
- **Run Plex as:** the same Windows account as before, so Plex keeps its library and sign-in. Windows needs that account's password to run a service as it; Setup checks it before changing anything.
- **Options:** start the tray app at sign-in, and a Start menu shortcut.

## Using it

- **Tray icon:**
  - **Left-click:** a status flyout with Open Plex, Restart and Stop, remote access for the last 24 hours, auxiliary apps, and a counter of how many people are watching.
  - **Right-click:** a menu that follows Windows' light or dark theme.
- **Settings:**
  - **General:** where Plex is installed; restart Plex if it stops by itself or stops answering; a **watchdog** that restarts Plex when it's running but stuck (answering very slowly, or a transcoder busy with nobody watching), never while someone is watching; wait for library folders (e.g. on a NAS) before starting Plex; Plex updates, with automatic install at the maintenance time; updates for this app (see below); **Copy diagnostics** (versions, status, settings and the last 200 log lines, with passwords and IP addresses removed); a list of every time Plex was down and why.
  - **Auxiliary apps:** programs started and stopped with Plex, such as Tautulli.
  - **Drive mappings:** network shares mapped to drive letters before Plex starts.
  - **Remote access:** watches whether Plex can be reached from outside your network and fixes it when it drops (asks Plex to test again, then turns remote access off and on, backing off up to every 4 hours). It shows 24-hour and 7-day timelines, a 31-day chart, a summary, recent drops and a full history window with details and CSV export. It records your public IP address and every fix tried, tags each drop as "Public IP changed", "Internet down" or "Plex", and gives advice such as setting up a manual port forward. A weekly summary goes out every Monday at 09:00.
  - **Optimise:** quick optimise, a deep clean (backs up the database, checks it, compacts it and rebuilds its indexes with Plex's own SQLite tool), clean-up of library trash, old bundles and caches, and a weekly schedule. Library trash is never emptied while a library folder is offline. **Database health** charts the database size and how long Plex was stopped over the last 8 deep cleans. Restoring a backup shows its date, size, Plex version and integrity check first, and backs up the current database so it can be undone.
  - **Notifications:** choose, for each kind of notification, whether it shows on this PC and/or goes to Home Assistant (see below).
  - **Tray & appearance:** light, dark or auto theme, start at sign-in, notifications, and export or import of all settings.
  - **Log:** the service log with filters and search.
- **Control:** administrators, the service's own account and members of the local *Plex Service Administrators* group get full control; other users see the status only.

## Updates for this app

Settings › General › **Plex Media Server Service updates** shows the installed version and checks the [releases on GitHub](https://github.com/planetpannett/plex-service/releases). It checks when Settings opens and once a day in the background (switch this off on the same page), with a notification and a dot on the tray flyout's settings button when a new version turns up. **Install** (on that page or in the flyout) downloads the new Setup and runs it: Windows asks for permission, then Setup upgrades in place and keeps your settings. **What's new** opens the release page.

**Install updates automatically** lets the service install new versions by itself at the maintenance time, when nobody is watching; the tray app reopens afterwards. Setup remembers the service account's password for this in Windows' protected store (readable only by administrators), so run Setup by hand once after turning it on. The password is removed when the app is uninstalled. The service's account must be an administrator.

## Home Assistant notifications

On the **Notifications** page, turn on **Send notifications to Home Assistant** and enter your MQTT broker (for example the Mosquitto add-on: the Home Assistant address, port 1883, and a Home Assistant user). **Send test** checks it.

Home Assistant then finds a **Plex Media Server Service** device by MQTT discovery, with:

- **Notification**: an event entity, fired for each notification (types `plex`, `remote_access`, `weekly_summary`, `library_folders`, `optimise`, `update`, `test`) with `title` and `message` attributes.
- **Plex running**, **Remote access** and **Watching** sensors for dashboards.

**Copy example automation** puts a ready-made automation on the clipboard that sends every notification to your phone with the Home Assistant companion app. Paste it into a new automation (Edit in YAML) and change `notify.mobile_app_YOUR_PHONE` to your phone.

## Windows SmartScreen

Setup isn't code-signed, so the first time you run a downloaded copy Windows may say *"Windows protected your PC"*. Click **More info**, then **Run anyway**. Automatic updates from Settings aren't affected.

## Where things are

The service account's `%LOCALAPPDATA%\Plex Service\` holds `Settings.json` (the same format as 1.x), daily logs, `PlexOutageHistory.json`, `RemoteAccessHistory.json`, `OptimiseHistory.json` and `Database Backups\`. Each user's tray settings are in `%APPDATA%\Plex Service\`.

To test the service in a window, stop it and run `PlexService.exe --console` from an administrator prompt in the install folder.
