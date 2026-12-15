//! MeshCore display settings chosen on this Pi's own admin page. They are
//! kept on the SD card and win over the boot server's, so a Pi moved to
//! another network can be set up there with no boot server.

use std::sync::{Mutex, MutexGuard};

use dmrboot_core::MeshcoreConfig;

use crate::{bootfile, sys};

pub const FILE: &str = "meshsetup.json";

static CURRENT: Mutex<Option<MeshcoreConfig>> = Mutex::new(None);

fn current() -> MutexGuard<'static, Option<MeshcoreConfig>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads what an earlier run saved on the card.
pub fn load() {
    *current() = std::fs::read(sys::boot_dir().join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
}

/// True when settings made on this Pi are in use.
pub fn is_local() -> bool {
    current().is_some()
}

/// What the display should use: this Pi's own settings, else the server's.
pub fn effective(server: &MeshcoreConfig) -> MeshcoreConfig {
    current().clone().unwrap_or_else(|| server.clone())
}

/// The saved file as bytes, for putting back after the card is rewritten.
pub fn saved_bytes() -> Option<Vec<u8>> {
    current()
        .as_ref()
        .and_then(|s| serde_json::to_vec_pretty(s).ok())
}

/// Writes the card (or, with `None`, goes back to the boot server's settings).
pub fn save(config: Option<MeshcoreConfig>) -> Result<(), String> {
    let data = match &config {
        Some(c) => Some(serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?),
        None => None,
    };
    bootfile::store(FILE, data.as_deref())?;
    *current() = config;
    Ok(())
}
