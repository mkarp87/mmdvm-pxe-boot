//! The virtual boot file tree served over TFTP and HTTP.
//!
//! `<serial>/config.txt` and `<serial>/cmdline.txt` are generated per device.
//! Every other path is a file from the boot image set (the device's pinned
//! version, otherwise the active one), whether or not it carries a serial prefix.

use std::path::{Component, Path, PathBuf};

use dmrboot_core::boot::{cmdline_txt, config_txt, BootParams, STAGE1};
use dmrboot_core::normalize_serial;
use dmrboot_core::wire::BootSource;

use crate::images::Images;
use crate::AppState;

pub enum Resolved {
    Generated(Vec<u8>),
    File(PathBuf),
}

/// Split `a/b/c` into an optional 8-hex serial prefix and the rest.
pub fn split_serial(path: &str) -> (Option<String>, String) {
    let p = path.trim_start_matches('/');
    if let Some((first, rest)) = p.split_once('/') {
        // 8 hex digits, or the 16 U-Boot uses (`serial#`, zero padded).
        if (first.len() == 8 || first.len() == 16) && first.chars().all(|c| c.is_ascii_hexdigit()) {
            return (normalize_serial(first), rest.to_string());
        }
    }
    (None, p.to_string())
}

/// Only plain relative components; no `..`, no absolute paths, no backslashes.
fn safe_rel(rel: &str) -> Option<PathBuf> {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return None;
    }
    let p = Path::new(rel);
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn resolve(state: &AppState, path: &str) -> Option<Resolved> {
    resolve_for(state, path, false)
}

/// `serving`: a Pi is actually fetching this file (not an admin page
/// looking), so boot progress may be recorded.
fn resolve_for(state: &AppState, path: &str, serving: bool) -> Option<Resolved> {
    let (serial, rest) = split_serial(path);
    let rel = safe_rel(&rest)?;
    if let Some(rest) = rest.strip_prefix("version/") {
        let (version, file) = rest.split_once('/')?;
        if !matches!(
            file,
            dmrboot_core::boot::KERNEL | dmrboot_core::boot::INITRAMFS
        ) {
            return None;
        }
        let base = Images::new(&state.data_dir)
            .dir(version)?
            .canonicalize()
            .ok()?;
        let full = base.join(file).canonicalize().ok()?;
        return (full.starts_with(&base) && full.is_file()).then_some(Resolved::File(full));
    }
    let device = serial
        .as_deref()
        .and_then(|s| state.db.device_by_serial(s).ok().flatten());

    let images = Images::new(&state.data_dir);
    let version = match device.as_ref() {
        Some(d) => images.for_device(&state.db, d),
        None => images.active(&state.db),
    };
    let name = rel.to_string_lossy().to_string();
    if serving {
        if let Some(s) = serial.as_deref() {
            if name == "step-image-ok" {
                crate::ubootguard::handover_started(state, s);
            } else if name == "config.txt" || name == dmrboot_core::boot::UBOOT_ENV {
                crate::ubootguard::boot_started(state, s, version.as_deref());
            }
        }
    }
    if matches!(
        name.as_str(),
        "step-dhcp-ok"
            | "step-kernel-ok"
            | "step-image-ok"
            | "step-booti-failed"
            | "step-image-failed"
            | "step-kernel-failed"
    ) {
        return Some(Resolved::Generated(b"OK\n".to_vec()));
    }
    // A Pi 4/5 restarted to try an SD slot but booting from the network
    // first asks for tryboot.txt: give it the normal config.
    if name == "config.txt"
        || name == "tryboot.txt"
        || name == "cmdline.txt"
        || name == dmrboot_core::boot::UBOOT_ENV
    {
        let server_url = state.public_url();
        let s = serial.clone().unwrap_or_default();
        apply_panic_delay(state);
        // uboot.txt is only asked for by a U-Boot that is already running
        // (from a card): always answer it, the fallback cannot apply there.
        let (light, http) = netboot_flags_for(
            state,
            version.as_deref(),
            &server_url,
            &s,
            name != dmrboot_core::boot::UBOOT_ENV,
        );
        let params = BootParams {
            serial: &s,
            server_url: &server_url,
            source: BootSource::Network,
            light,
            uboot: http.is_some(),
        };
        let cfg = device
            .as_ref()
            .filter(|d| d.is_approved())
            .map(|d| &d.config);
        if name == dmrboot_core::boot::UBOOT_ENV {
            let (ip, port) = http.unwrap_or((std::net::Ipv4Addr::UNSPECIFIED, 0));
            if port == 0 {
                return None;
            }
            let uh = dmrboot_core::boot::UbootHttp {
                ip,
                port,
                serial: &s,
            };
            use sha2::{Digest, Sha256};
            let version = version.as_deref()?;
            let base = images.dir(version)?.canonicalize().ok()?;
            let old = if s.is_empty() {
                String::new()
            } else {
                format!("{s}/")
            };
            let pinned = format!("{old}version/{version}/");
            let mut env = dmrboot_core::boot::uboot_env(cfg, &params, &uh);
            for (name, var, tvar) in [
                (dmrboot_core::boot::KERNEL, "dmr_kernel_sha", "dmr_tkernel"),
                (dmrboot_core::boot::INITRAMFS, "dmr_image_sha", "dmr_timage"),
            ] {
                let path = base.join(name).canonicalize().ok()?;
                if !path.starts_with(&base) || !path.is_file() {
                    return None;
                }
                let bytes = std::fs::read(path).ok()?;
                if bytes.is_empty() {
                    return None;
                }
                let hash = hex::encode(Sha256::digest(&bytes));
                env.push_str(&format!("{var}={hash}\n"));
                let http_var = if name == dmrboot_core::boot::KERNEL {
                    "dmr_kernel"
                } else {
                    "dmr_image"
                };
                let size_var = if name == dmrboot_core::boot::KERNEL {
                    "dmr_kernel_size"
                } else {
                    "dmr_image_size"
                };
                env.push_str(&format!("{size_var}={:x}\n", bytes.len()));
                env = env.replace(
                    &format!("{http_var}={ip}:/boot/{old}{name}\n"),
                    &format!("{http_var}={ip}:/boot/{pinned}{name}\n"),
                );
                env = env.replace(
                    &format!("{tvar}={old}{name}\n"),
                    &format!("{tvar}={pinned}{name}\n"),
                );
            }
            return Some(Resolved::Generated(env.into_bytes()));
        }
        if name != "cmdline.txt" {
            if let Some(s) = &serial {
                let _ = state.db.mark_boot(s);
            }
            return Some(Resolved::Generated(config_txt(cfg, &params).into_bytes()));
        }
        return Some(Resolved::Generated(cmdline_txt(cfg, &params).into_bytes()));
    }

    let dir = images.dir(&version?)?;
    let full = dir.join(&rel);
    // Refuse symlinks that leave the image directory.
    let canon = full.canonicalize().ok()?;
    let base = dir.canonicalize().ok()?;
    if !canon.starts_with(&base) || !canon.is_file() {
        return None;
    }
    Some(Resolved::File(canon))
}

/// Whether a Pi booting `version` over the network gets the light first
/// stage and U-Boot (and U-Boot's download address). The device page shows
/// the same thing the Pi is served.
/// Applies the site's kernel panic delay before a command line is generated.
pub fn apply_panic_delay(state: &AppState) {
    let secs = state.db.setting_i64("kernel_panic_secs", 10).clamp(0, 3600) as u32;
    dmrboot_core::boot::PANIC_SECS.store(secs, std::sync::atomic::Ordering::Relaxed);
}

pub fn netboot_flags(
    state: &AppState,
    version: Option<&str>,
    server_url: &str,
    serial: &str,
) -> (bool, Option<(std::net::Ipv4Addr, u16)>) {
    netboot_flags_for(state, version, server_url, serial, true)
}

/// `honor_fallback`: leave U-Boot out for a Pi whose last U-Boot handover
/// failed (see `ubootguard`).
fn netboot_flags_for(
    state: &AppState,
    version: Option<&str>,
    server_url: &str,
    serial: &str,
    honor_fallback: bool,
) -> (bool, Option<(std::net::Ipv4Addr, u16)>) {
    let images = Images::new(&state.data_dir);
    let image_dir = version.and_then(|v| images.dir(v));
    // The small first stage, when the image has one and the site allows it.
    let light = !server_url.is_empty()
        && !serial.is_empty()
        && state.db.setting_bool("light_boot", true)
        && image_dir.as_ref().is_some_and(|d| d.join(STAGE1).is_file());
    let http = if state.db.setting_bool("uboot_boot", true)
        && !(honor_fallback && crate::ubootguard::blocked(state, serial, version))
        && image_dir
            .as_ref()
            .is_some_and(|d| d.join(dmrboot_core::boot::UBOOT).is_file())
    {
        uboot_http(server_url)
    } else {
        None
    };
    (light, http)
}

fn uboot_http(server_url: &str) -> Option<(std::net::Ipv4Addr, u16)> {
    dmrboot_core::boot::http_target(server_url)
}

pub fn read(state: &AppState, path: &str) -> Option<Vec<u8>> {
    match resolve_for(state, path, true)? {
        Resolved::Generated(b) => Some(b),
        Resolved::File(p) => std::fs::read(p).ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_serial_prefix() {
        assert_eq!(
            split_serial("9f3a21c7/start4.elf"),
            (Some("9f3a21c7".into()), "start4.elf".into())
        );
        assert_eq!(split_serial("/bootcode.bin"), (None, "bootcode.bin".into()));
        assert_eq!(
            split_serial("overlays/x.dtbo"),
            (None, "overlays/x.dtbo".into())
        );
    }

    #[test]
    fn rejects_traversal() {
        assert!(safe_rel("../etc/passwd").is_none());
        assert!(safe_rel("/etc/passwd").is_none());
        assert!(safe_rel("a\\b").is_none());
        assert!(safe_rel("overlays/disable-bt.dtbo").is_some());
    }
}
