//! Network fallback for a Pi whose U-Boot handover to Linux failed.
//!
//! On the Pi 3B+ U-Boot drives the USB bus for Ethernet. When the handover
//! goes wrong, Linux starts without USB: no Ethernet, no keyboard, and the
//! agent never reaches the server. The server sees this from the outside:
//! U-Boot fetched `step-image-ok` (it is about to start Linux) and the next
//! thing from that Pi is a new boot instead of the agent checking in. From
//! then on that Pi gets the firmware's own network boot (no U-Boot) for that
//! image. A new image gets U-Boot again.

use crate::AppState;

fn pending_key(serial: &str) -> String {
    format!("uboot_pending:{serial}")
}

fn failed_key(serial: &str) -> String {
    format!("uboot_failed:{serial}")
}

/// U-Boot is about to start Linux (it fetched `step-image-ok`).
pub fn handover_started(state: &AppState, serial: &str) {
    let _ = state.db.set_setting(&pending_key(serial), "1");
}

/// The agent reached the server: the last handover worked.
pub fn checked_in(state: &AppState, serial: &str) {
    if state.db.setting_bool(&pending_key(serial), false) {
        let _ = state.db.set_setting(&pending_key(serial), "0");
    }
}

/// A new boot began (the Pi asked for its config). A handover still pending
/// means the last U-Boot boot never reached the server.
pub fn boot_started(state: &AppState, serial: &str, version: Option<&str>) {
    if !state.db.setting_bool(&pending_key(serial), false) {
        return;
    }
    let _ = state.db.set_setting(&pending_key(serial), "0");
    let Some(version) = version else {
        return;
    };
    let _ = state.db.set_setting(&failed_key(serial), version);
    state.db.audit(
        "server",
        "uboot-fallback",
        &format!(
            "{serial}: U-Boot started image {version} but the Pi never checked in; \
             using the firmware's network boot for this Pi until a new image"
        ),
    );
}

/// Whether this Pi must not get U-Boot for `version`.
pub fn blocked(state: &AppState, serial: &str, version: Option<&str>) -> bool {
    match version {
        Some(v) if !serial.is_empty() => {
            state.db.setting(&failed_key(serial)).as_deref() == Some(v)
        }
        _ => false,
    }
}
