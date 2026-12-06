//! The right-click menu: a native Windows menu, so it follows Windows' own light/dark look.

use std::collections::HashMap;

use pms_common::{PlexState, RemoteState, StatusInfo};
use tray_icon::menu::{Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu};

#[derive(Clone, Debug)]
pub enum MenuAction {
    OpenPlex,
    Restart,
    Stop,
    Start,
    OpenAux(String),
    DataFolder,
    ViewLog,
    Settings,
    Exit,
}

pub struct BuiltMenu {
    pub menu: Menu,
    pub actions: HashMap<MenuId, MenuAction>,
}

/// Something that changes what the menu shows; the menu is rebuilt only when this changes.
pub fn signature(status: Option<&StatusInfo>) -> String {
    match status {
        None => "offline".into(),
        Some(s) => {
            let aux: Vec<String> = s.aux.iter().map(|a| format!("{}|{}", a.name, a.url)).collect();
            format!("{:?}|{}|{:?}|{}", s.plex, s.can_manage, s.remote.state, aux.join(","))
        }
    }
}

pub fn build(status: Option<&StatusInfo>) -> BuiltMenu {
    let menu = Menu::new();
    let mut actions = HashMap::new();

    fn add(
        menu: &Menu,
        actions: &mut HashMap<MenuId, MenuAction>,
        text: &str,
        enabled: bool,
        action: Option<MenuAction>,
    ) {
        let item = MenuItem::new(text, enabled, None);
        if let Some(a) = action {
            actions.insert(item.id().clone(), a);
        }
        let _ = menu.append(&item);
    }

    match status {
        None => {
            add(&menu, &mut actions, "○  Can't reach the Plex Media Server service", false, None);
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
        Some(s) => {
            let plex_line = match s.plex {
                PlexState::Running => "●  Plex is running",
                PlexState::Updating => "◐  Plex is updating",
                PlexState::Starting => "◐  Plex is starting",
                PlexState::Stopping => "◐  Plex is stopping",
                PlexState::Stopped => "○  Plex is stopped",
            };
            add(&menu, &mut actions, plex_line, false, None);
            if !matches!(s.remote.state, RemoteState::NotMonitoring | RemoteState::PlexNotRunning) {
                let mark = match s.remote.state {
                    RemoteState::Reachable => "●",
                    RemoteState::NotReachable | RemoteState::InternetDown => "✕",
                    _ => "◐",
                };
                add(&menu, &mut actions, &format!("{mark}  Remote access: {}", s.remote.state.describe().to_lowercase()), false, None);
            }
            let _ = menu.append(&PredefinedMenuItem::separator());

            let running = s.plex == PlexState::Running;
            add(&menu, &mut actions, "Open Plex", running, Some(MenuAction::OpenPlex));
            if s.can_manage {
                if running {
                    add(&menu, &mut actions, "Restart Plex", true, Some(MenuAction::Restart));
                    add(&menu, &mut actions, "Stop Plex", true, Some(MenuAction::Stop));
                } else if s.plex == PlexState::Stopped {
                    add(&menu, &mut actions, "Start Plex", true, Some(MenuAction::Start));
                }
            }
            let _ = menu.append(&PredefinedMenuItem::separator());

            let with_url: Vec<_> = s.aux.iter().filter(|a| !a.url.trim().is_empty()).collect();
            if !with_url.is_empty() {
                let sub = Submenu::new("Auxiliary apps", true);
                for app in with_url {
                    let item = MenuItem::new(format!("Open {}", app.name), true, None);
                    actions.insert(item.id().clone(), MenuAction::OpenAux(app.url.clone()));
                    let _ = sub.append(&item);
                }
                let _ = menu.append(&sub);
            }
            add(&menu, &mut actions, "PMS data folder", true, Some(MenuAction::DataFolder));
            add(&menu, &mut actions, "View log", true, Some(MenuAction::ViewLog));
            let _ = menu.append(&PredefinedMenuItem::separator());
            add(&menu, &mut actions, "Settings…", true, Some(MenuAction::Settings));
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
    }
    add(&menu, &mut actions, "Exit", true, Some(MenuAction::Exit));
    BuiltMenu { menu, actions }
}
