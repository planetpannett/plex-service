//! Shared by the Plex Media Server service, its tray app and Setup.

pub mod ipc;
pub mod logger;
pub mod model;
pub mod settings;
pub mod summary;
pub mod win;

pub use model::*;
pub use settings::*;

/// Product version shown everywhere.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name of the Windows service (unchanged from 1.x so upgrades replace it).
pub const SERVICE_NAME: &str = "PlexService";

/// Local group whose members get full control without being administrators.
pub const ADMIN_GROUP: &str = "Plex Service Administrators";

/// Plex's own registry key (under the service account's HKEY_CURRENT_USER).
pub const PLEX_REG_KEY: &str = r"Software\Plex, Inc.\Plex Media Server";
