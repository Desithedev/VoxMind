//! Tauri IPC command handlers wired into `tauri_specta::collect_commands!`.

mod intelligence;
mod mcp;
mod meetings;
mod models;
mod session;
mod settings;
mod webhooks;

use std::sync::Arc;

use crate::session::SessionManager;

/// Shared Tauri managed state wrapper around [`SessionManager`].
pub type SharedSessionManager = Arc<SessionManager>;

pub use self::intelligence::*;
pub use self::mcp::*;
pub use self::meetings::*;
pub use self::models::*;
pub use self::session::*;
pub use self::settings::*;
pub use self::webhooks::*;
