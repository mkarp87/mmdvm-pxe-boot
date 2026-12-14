//! Shared types and config generation for the DMR endpoint boot server and the
//! endpoint agent. Nothing in here does I/O.

pub mod boot;
pub mod build;
pub mod camwall;
pub mod eeprom;
pub mod fingerprint;
pub mod ini;
pub mod meshcore;
pub mod model;
pub mod pistar;
pub mod profiles;
pub mod roles;
pub mod sdcard;
pub mod validate;
pub mod wire;

pub use fingerprint::{fingerprint, normalize_serial};
pub use model::*;
