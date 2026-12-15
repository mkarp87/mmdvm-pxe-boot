//! dmrboot-agent: runs on each RAM-only Pi. Enrolls with the boot server,
//! fetches its config (or falls back to the SD card's copy), applies hostname
//! and network, supervises MMDVMHost / P25Gateway, serves a read-only status
//! page, sends heartbeats and runs commands from the admin UI.

mod bootfile;
mod cal;
mod camsetup;
mod camweb;
mod client;
mod clock;
mod dmrids;
mod eeprom;
mod flash;
mod localadmin;
mod meshsetup;
mod modem;
mod mqtt;
mod netwatch;
mod rf;
mod sd;
mod ssh;
mod state;
mod stream;
mod supervisor;
mod sys;
mod web;

use std::thread;
use std::time::Duration;

use dmrboot_core::boot::placeholder_hostname;
use dmrboot_core::wire::{
    CommandKind, ConfigSource, DeviceFile, DeviceState, EnrollFile, Heartbeat, Hello, ModeStatus,
};
use dmrboot_core::DeviceConfig;

use client::{ApiError, Client};
use state::{Enrollment, Maintenance, Shared};
use sys::{now, Cmdline};

const HEARTBEAT_SECS: u64 = 20;

fn hello(shared: &Shared) -> Hello {
    let g = shared.lock();
    Hello {
        serial: g.id.serial.clone(),
        mac: g.id.mac.clone(),
        model: g.id.model.clone(),
        image_version: g.id.image_version.clone(),
        boot_source: g.id.boot_source,
        boot_slot: g.id.boot_slot,
        enroll_key: g.enroll_key.clone(),
    }
}

/// Installs a config. Network settings are re-applied only when they changed.
fn apply(shared: &Shared, cfg: DeviceConfig, revision: i64, source: ConfigSource) {
    let (net_changed, changed) = {
        let g = shared.lock();
        let prev = g.config.as_ref();
        (
            prev.map(|p| p.network != cfg.network || p.hostname != cfg.hostname)
                .unwrap_or(true),
            prev != Some(&cfg),
        )
    };
    if net_changed {
        for note in sys::apply_network(&cfg.hostname, &cfg.network) {
            shared.agent_log(note);
        }
    }
    let mut g = shared.lock();
    if changed {
        g.generation += 1;
    }
    g.config = Some(cfg);
    g.revision = revision;
    g.config_source = source;
    drop(g);
    if changed {
        shared.agent_log(format!("applied config rev {revision} from {source:?}"));
    }
}

/// The per-device SD card's `device.json`, if it belongs to this Pi.
fn sd_device_config(shared: &Shared) -> Option<DeviceFile> {
    use sha2::{Digest, Sha256};
    let dir = sys::boot_dir();
    let serial = shared.lock().id.serial.clone();
    let valid = |bytes: &[u8]| -> Option<DeviceFile> {
        let df: DeviceFile = serde_json::from_slice(bytes).ok()?;
        (dmrboot_core::normalize_serial(&df.serial).as_deref() == Some(serial.as_str()))
            .then_some(df)
    };
    if let Ok(data) = std::fs::read(dir.join("device.json")) {
        if let Some(df) = valid(&data) {
            return Some(df);
        }
    }
    let data = std::fs::read(dir.join("device-backup.json")).ok()?;
    let sum = std::fs::read_to_string(dir.join("device-backup.sha256")).ok()?;
    if hex::encode(Sha256::digest(&data)) != sum.trim() {
        return None;
    }
    valid(&data)
}

fn heartbeat_body(shared: &Shared) -> Heartbeat {
    let h = hello(shared);
    let eeprom = eeprom::status(&h.model);
    let mut g = shared.lock();
    let modes = g
        .links
        .iter()
        .map(|(m, (l, since))| ModeStatus {
            mode: *m,
            link: *l,
            since: *since,
        })
        .collect();
    let results = std::mem::take(&mut g.results);
    let mut health = sys::health();
    health.time_source = g.time_source.clone();
    let feeder_id = g
        .config
        .as_ref()
        .filter(|c| c.role == dmrboot_core::DeviceRole::FlightAware)
        .and_then(|_| supervisor::cached_feeder_id());
    Heartbeat {
        hello: h,
        hostname: sys::hostname(),
        address: sys::eth0_address().unwrap_or_default(),
        config_source: g.config_source,
        config_revision: g.revision,
        modes,
        modem_info: g.modem_info.clone(),
        modem_uart: g.modem_uart.clone(),
        health,
        // Calls and logs now go up on their own stream (see stream.rs).
        last_heard: Vec::new(),
        log_tail: Vec::new(),
        results,
        maintenance_open: g.maintenance.as_ref().is_some_and(|m| m.until > now()),
        sd: g.sd.clone(),
        feeder_id,
        eeprom,
    }
}

fn run_command(shared: &Shared, client: &Client, id: i64, kind: CommandKind) {
    match kind {
        CommandKind::RestartModes => {
            shared.lock().generation += 1;
            shared.agent_log("restarting modes (admin request)");
            shared.push_result(id, true, "modes restarted".into());
        }
        CommandKind::DetectModem => {
            let info = flash::detect(shared);
            let ok =
                !info.starts_with("the modem did not") && !info.starts_with("no configuration");
            shared.push_result(id, ok, info);
        }
        CommandKind::Reboot => {
            shared.agent_log("rebooting (admin request)");
            shared.push_result(id, true, "rebooting".into());
            let _ = client.heartbeat(&heartbeat_body(shared));
            if sys::may_change_system() {
                let _ = sys::run("reboot", &[]);
            }
        }
        CommandKind::Flash {
            method,
            port,
            firmware_sha256,
            firmware_name,
            ..
        } => {
            let serial = shared.lock().id.serial.clone();
            match client.firmware(&firmware_sha256, &serial) {
                Ok(data) => {
                    let (ok, out) = flash::flash(shared, &method, &port, &firmware_name, &data);
                    shared.push_result(id, ok, out);
                }
                Err(e) => shared.push_result(id, false, format!("download failed: {e}")),
            }
        }
        CommandKind::OpenMaintenance {
            port,
            otp_sha256,
            until,
            profile,
            method,
        } => {
            let already = shared.lock().maintenance.as_ref().map(|m| m.port);
            shared.lock().maintenance = Some(Maintenance {
                port,
                otp_sha256,
                until,
                profile,
                method,
            });
            if already != Some(port) {
                let sh = shared.clone();
                thread::spawn(move || web::run_maintenance(sh, port));
            }
            shared.push_result(id, true, format!("maintenance page open on port {port}"));
        }
        CommandKind::CloseMaintenance => {
            shared.lock().maintenance = None;
            shared.push_result(id, true, "maintenance page closed".into());
        }
        CommandKind::WriteSdCard { full } => {
            // The sd thread answers when it has written (or refused).
            shared.lock().sd_request = Some((id, full));
        }
        CommandKind::ScanSdCard => {
            // The sd thread owns the card and answers with what it found.
            shared.lock().sd_scan_request = Some(id);
        }
        CommandKind::StageEeprom {
            recovery_sha256,
            image_sha256,
            sig_sha256,
        } => {
            // The sd thread owns the card and answers when it has written (or refused).
            shared.lock().sd_eeprom_request =
                Some((id, [recovery_sha256, image_sha256, sig_sha256]));
        }
        CommandKind::WriteSdSlot { slot, make_main } => match slot.as_str() {
            "a" | "b" => {
                let c = slot.chars().next().unwrap_or('a');
                shared.lock().sd_slot_request = Some((id, c, make_main));
            }
            _ => shared.push_result(id, false, format!("unknown slot {slot}")),
        },
    }
}

/// Small per-device jitter so Pis do not poll in lockstep after a power cut.
fn jitter(shared: &Shared) -> u64 {
    let s = shared.lock().id.serial.clone();
    u64::from_str_radix(&s, 16).unwrap_or(0) % 7
}

fn main() {
    // `dmrboot-agent probe-sd [device]`: show what the SD writer thinks of a card.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("probe-sd") {
        let path = args
            .get(2)
            .map(std::path::PathBuf::from)
            .unwrap_or_else(sd::device_path);
        let p = sd::probe(&path);
        println!(
            "{}: {} ({} MB) {}",
            path.display(),
            p.state.label(),
            p.size / (1024 * 1024),
            p.note
        );
        if let Some(c) = p.card {
            println!("{}", serde_json::to_string_pretty(&c).unwrap_or_default());
        }
        return;
    }
    let cmdline = Cmdline::load();
    let id = sys::identity(&cmdline);
    let enroll: Option<EnrollFile> = std::fs::read(sys::boot_dir().join("enroll.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
    let server_url = std::env::var("DMRBOOT_SERVER")
        .ok()
        .or_else(|| cmdline.get("dmrboot.server").map(|s| s.to_string()))
        .or_else(|| enroll.as_ref().map(|e| e.server_url.clone()))
        .unwrap_or_default();
    let key = enroll.map(|e| e.enroll_key).unwrap_or_default();

    camsetup::load();
    meshsetup::load();
    let shared = Shared::new(id, server_url.clone(), key);
    let banner = {
        let g = shared.lock();
        format!(
            "dmrboot-agent {} serial {} fingerprint {} image {} booted from {}",
            env!("CARGO_PKG_VERSION"),
            g.id.serial,
            g.fingerprint,
            g.id.image_version,
            g.id.boot_source.label()
        )
    };
    shared.agent_log(banner);
    if server_url.is_empty() {
        shared.agent_log("no boot server URL (dmrboot.server= or enroll.json); running from the SD card's config only");
    }
    // Until approved, use a hostname that identifies the Pi.
    let cur = sys::hostname();
    if cmdline.get("dmrboot.hostname").is_none()
        && (cur.is_empty() || cur == "buildroot" || cur == "dmrboot")
        && sys::may_change_system()
    {
        let name = placeholder_hostname(&shared.lock().id.serial);
        let _ = sys::run("hostname", &[&name]);
    }

    {
        let sh = shared.clone();
        thread::spawn(move || supervisor::run(sh));
        let sh = shared.clone();
        thread::spawn(move || web::run_status(sh));
        let sh = shared.clone();
        thread::spawn(move || stream::run_mqtt(sh));
        let sh = shared.clone();
        thread::spawn(move || stream::run_uploader(sh));
        let sh = shared.clone();
        thread::spawn(move || ssh::run(sh));
        let sh = shared.clone();
        thread::spawn(move || sd::run(sh));
        let sh = shared.clone();
        thread::spawn(move || dmrids::run(sh));
        let sh = shared.clone();
        thread::spawn(move || netwatch::run(sh));
    }
    let mut clock = clock::Clock::default();
    clock.refresh(&shared);

    let client = Client::new(&server_url);
    let mut offline_backoff = 10u64;
    let mut known_to_server = false;
    let mut hb_secs = HEARTBEAT_SECS;
    let watcher = Client::with_timeout(&server_url, Duration::from_secs(35));
    let mut watch_supported = true;

    loop {
        let mut sleep = hb_secs;
        let mut watch_ready = false;
        let source = shared.lock().config_source;

        // 1. Until the running config comes from the server, ask for it.
        if source != ConfigSource::Server && !server_url.is_empty() {
            match client.hello(&hello(&shared)) {
                Ok(r) => {
                    known_to_server = true;
                    offline_backoff = 10;
                    shared.lock().last_server_contact = now();
                    clock.update(&shared, &r.time);
                    shared.lock().ssh = r.ssh.clone();
                    match r.state {
                        DeviceState::Approved => {
                            shared.lock().enrollment = Enrollment::Approved;
                            if let Some(cfg) = r.config {
                                apply(&shared, cfg, r.revision, ConfigSource::Server);
                            }
                        }
                        DeviceState::Pending => {
                            let first = shared.lock().enrollment != Enrollment::Pending;
                            shared.lock().enrollment = Enrollment::Pending;
                            if first {
                                shared.agent_log(format!(
                                    "waiting for approval; fingerprint {}; checking again every {} min (power-cycle to check now)",
                                    r.fingerprint,
                                    r.retry_after.max(60) / 60
                                ));
                            }
                            sleep = r.retry_after.max(5);
                        }
                        DeviceState::Rejected => {
                            let mut g = shared.lock();
                            if g.enrollment != Enrollment::Rejected {
                                g.enrollment = Enrollment::Rejected;
                                g.config = None;
                                g.generation += 1;
                                drop(g);
                                shared.agent_log("rejected by the boot server; modes stopped");
                            }
                            sleep = 300;
                        }
                    }
                }
                Err(ApiError::Refused(code, body)) => {
                    shared.agent_log(format!(
                        "boot server refused this Pi ({code}): {}",
                        body.trim()
                    ));
                    shared.lock().enrollment = if code == 403 {
                        Enrollment::Rejected
                    } else {
                        Enrollment::Contacting
                    };
                    sleep = 60;
                }
                Err(e) => {
                    let mut g = shared.lock();
                    let was = g.enrollment;
                    g.enrollment = Enrollment::Offline;
                    let have_cfg = g.config.is_some();
                    drop(g);
                    if was != Enrollment::Offline {
                        shared.agent_log(format!("boot server {e}"));
                    }
                    if !have_cfg {
                        if let Some(df) = sd_device_config(&shared) {
                            shared.agent_log(
                                "using the settings stored on the SD card until the server answers",
                            );
                            if df.config.role == dmrboot_core::DeviceRole::Mmdvm
                                && df.config.dmr.enabled
                                && df.config.dmr.master_password.is_empty()
                            {
                                shared.agent_log("the SD card has no master password; DMR logs in once the server answers");
                            }
                            shared.lock().ssh = df.ssh.clone();
                            apply(&shared, df.config, df.revision, ConfigSource::SdCard);
                        }
                    }
                    sleep = offline_backoff;
                    offline_backoff = (offline_backoff * 2).min(60);
                }
            }
        }

        // 2. Heartbeat: status up, commands down.
        if known_to_server && !server_url.is_empty() {
            match client.heartbeat(&heartbeat_body(&shared)) {
                Ok(reply) => {
                    watch_ready = true;
                    offline_backoff = 10;
                    {
                        let mut g = shared.lock();
                        g.last_server_contact = now();
                        if g.enrollment == Enrollment::Offline
                            && g.config_source == ConfigSource::Server
                        {
                            g.enrollment = Enrollment::Approved;
                        }
                    }
                    clock.update(&shared, &reply.time);
                    if reply.interval_secs > 0 {
                        hb_secs = reply.interval_secs.clamp(5, 300);
                    }
                    shared.lock().ssh = reply.ssh.clone();
                    shared.lock().sd_policy = Some(reply.sd.clone());
                    let (src, rev) = {
                        let g = shared.lock();
                        (g.config_source, g.revision)
                    };
                    if src == ConfigSource::Server && reply.config_revision != rev {
                        // Settings changed in the admin UI: fetch them on the next pass.
                        shared.agent_log(format!(
                            "server has config rev {}; reloading",
                            reply.config_revision
                        ));
                        shared.lock().config_source = ConfigSource::None;
                        sleep = 1;
                    }
                    for c in reply.commands {
                        shared.agent_log(format!(
                            "command {}: {:?}",
                            c.id,
                            std::mem::discriminant(&c.kind)
                        ));
                        run_command(&shared, &client, c.id, c.kind);
                    }
                    if !shared.lock().results.is_empty() {
                        sleep = 1;
                    }
                }
                Err(ApiError::Refused(404, _)) => {
                    // Deleted on the server: enroll again, keep running meanwhile.
                    shared.agent_log("the boot server no longer knows this Pi; enrolling again");
                    known_to_server = false;
                    shared.lock().config_source = ConfigSource::None;
                    sleep = 5;
                }
                Err(e) => {
                    if shared.lock().enrollment != Enrollment::Offline {
                        shared.agent_log(format!("heartbeat failed: {e}; still running from RAM"));
                    }
                    if !matches!(e, ApiError::Refused(..)) {
                        shared.lock().enrollment = Enrollment::Offline;
                    }
                    sleep = offline_backoff;
                    offline_backoff = (offline_backoff * 2).min(60);
                }
            }
        }

        clock.refresh(&shared);
        if watch_ready && watch_supported && sleep >= hb_secs {
            let snapshot = {
                let g = shared.lock();
                if g.enrollment == Enrollment::Approved && g.config_source == ConfigSource::Server {
                    g.sd_policy
                        .clone()
                        .map(|sd| (g.revision, sd, g.ssh.clone()))
                } else {
                    None
                }
            };
            if let Some((revision, sd, ssh)) = snapshot {
                let started = std::time::Instant::now();
                // Reopen every 25 seconds, but retain the configured heartbeat interval.
                let mut remaining = sleep;
                loop {
                    let span = remaining.min(25);
                    match watcher.watch(&hello(&shared), revision, span, &sd, &ssh) {
                        Ok(true) => break,
                        Ok(false) if remaining > span => remaining -= span,
                        Ok(false) => break,
                        Err(ApiError::Refused(404 | 405, _)) => {
                            watch_supported = false;
                            thread::sleep(
                                Duration::from_secs(sleep).saturating_sub(started.elapsed()),
                            );
                            break;
                        }
                        Err(_) => {
                            // Avoid a tight retry loop if the server or link goes away.
                            thread::sleep(Duration::from_secs(2));
                            break;
                        }
                    }
                }
                continue;
            }
        }
        thread::sleep(Duration::from_secs(
            sleep + if sleep >= hb_secs { jitter(&shared) } else { 0 },
        ));
    }
}
