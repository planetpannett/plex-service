# Plex Media Server Service 2.0.1

<p align="center"><img src="assets/logo.png" alt="Plex Media Server Service logo" width="128"></p>

Runs Plex Media Server as a Windows service, so it starts with the PC without anyone signing in, with a tray app to control it. Written in Rust, based on [cjmurph/PmsService](https://github.com/cjmurph/PmsService).

<p align="center"><img src="docs/screenshots/flyout.png" alt="Tray flyout" width="380"></p>

| Remote access | Optimise |
| --- | --- |
| ![Remote access](docs/screenshots/remote.png) | ![Optimise](docs/screenshots/optimise.png) |
| **Tray & appearance** | **Setup** |
| ![Tray and appearance](docs/screenshots/appearance.png) | ![Setup](docs/screenshots/setup.png) |

## Build

Double-click **build.bat**. It needs:

- **Rust** from <https://rustup.rs>, using the default MSVC toolchain.
- **Visual Studio** with *Desktop development with C++*, for the linker and the icon compiler.
- **WiX Toolset v3**, which makes the Windows Installer package packed inside Setup.

When it finishes, `dist\` contains:

- `PlexMediaServerService-2.0.1-Setup.exe`: the installer
- `PlexMediaServerService-2.0.1.msi`: the same install with plain Windows Installer screens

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
  - **General:** where Plex is installed; restart Plex if it stops by itself or stops answering; wait for library folders (e.g. on a NAS) before starting Plex; Plex updates, with automatic install at the maintenance time; updates for this app (see below); a list of every time Plex was down and why.
  - **Auxiliary apps:** programs started and stopped with Plex, such as Tautulli.
  - **Drive mappings:** network shares mapped to drive letters before Plex starts.
  - **Remote access:** watches whether Plex can be reached from outside your network and fixes it when it drops (asks Plex to test again, then turns remote access off and on, backing off up to every 4 hours). It shows 24-hour and 7-day timelines, a 31-day chart, a summary, recent drops and a full history window with details and CSV export. It records your public IP address and every fix tried, and gives advice such as setting up a manual port forward.
  - **Optimise:** quick optimise, a deep clean (backs up the database, checks it, compacts it and rebuilds its indexes with Plex's own SQLite tool), clean-up of library trash, old bundles and caches, and a weekly schedule. Library trash is never emptied while a library folder is offline.
  - **Tray & appearance:** light, dark or auto theme, start at sign-in, notifications, and export or import of all settings.
  - **Log:** the service log with filters and search.
- **Control:** administrators, the service's own account and members of the local *Plex Service Administrators* group get full control; other users see the status only.

## Updates for this app

Settings › General › **Plex Media Server Service updates** shows the installed version and checks the [releases on GitHub](https://github.com/planetpannett/plex-service/releases). It checks when Settings opens and once a day in the background (switch this off on the same page), with a notification the first time a new version turns up. **Install** downloads the new Setup and runs it: Windows asks for permission, then Setup upgrades in place and keeps your settings. **What's new** opens the release page.

## Where things are

The service account's `%LOCALAPPDATA%\Plex Service\` holds `Settings.json` (the same format as 1.x), daily logs, `PlexOutageHistory.json`, `RemoteAccessHistory.json`, `OptimiseHistory.json` and `Database Backups\`. Each user's tray settings are in `%APPDATA%\Plex Service\`.

To test the service in a window, stop it and run `PlexService.exe --console` from an administrator prompt in the install folder.
