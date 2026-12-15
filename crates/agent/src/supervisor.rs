//! Runs MMDVM-Host, DMRGateway (DMR on) and P25Gateway (P25 on), captures
//! their console output into the RAM log, tracks link state, restarts them
//! when they exit, and restarts DMRGateway if the master login stays down.
//!
//! Never reboots the Pi because a network or the master is unreachable.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

use dmrboot_core::ini::{
    display_ini, dmr_gateway_ini, dstar_gateway_ini, mmdvm_ini, nxdn_gateway_ini, nxdn_hosts_json,
    p25_gateway_ini, p25_hosts_json, DISPLAY_INI, DMRGW_INI, DSTARGW_INI, DSTAR_HOSTS_DIR,
    MMDVM_INI, NXDNGW_INI, NXDN_HOSTS_JSON, NXDN_HOSTS_TXT, P25GW_INI, P25_HOSTS_JSON,
    P25_HOSTS_TXT, RUN_DIR,
};
use dmrboot_core::roles::{
    dump1090_args, httpd_args, piaware_conf, readsb_args, DUMP1090_DIR, ENDPOINT_TOML, HTTPD_CONF,
    PIAWARE_CACHE, PIAWARE_CONF, READSB_DIR, SKYAWARE_HTML, TAR1090_HTML,
};
use dmrboot_core::wire::LinkState;
use dmrboot_core::{DeviceConfig, DeviceRole, DisplayKind, Mode};

use crate::state::Shared;
use crate::sys::{env, now};

const BACKOFF_START: u64 = 5;
const BACKOFF_MAX: u64 = 60;
/// Restart DMRGateway after this long without a master login, doubling up to 30 minutes.
const STUCK_START: u64 = 300;
const STUCK_MAX: u64 = 1800;

struct Proc {
    name: &'static str,
    bin: String,
    args: Vec<String>,
    child: Option<Child>,
    started: u64,
    backoff: u64,
    restart_at: Option<u64>,
    stuck_after: u64,
}

impl Proc {
    fn new(name: &'static str, bin: String, ini: &'static str) -> Self {
        Self::with_args(name, bin, vec![ini.to_string()])
    }

    fn with_args(name: &'static str, bin: String, args: Vec<String>) -> Self {
        Proc {
            name,
            bin,
            args,
            child: None,
            started: 0,
            backoff: BACKOFF_START,
            restart_at: Some(0),
            stuck_after: STUCK_START,
        }
    }

    fn start(&mut self, shared: &Shared) {
        let mut cmd = Command::new(&self.bin);
        cmd.args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Ok(mut child) => {
                shared.agent_log(format!("started {} (pid {})", self.name, child.id()));
                for stream in [
                    child
                        .stdout
                        .take()
                        .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                    child
                        .stderr
                        .take()
                        .map(|s| Box::new(s) as Box<dyn std::io::Read + Send>),
                ]
                .into_iter()
                .flatten()
                {
                    let sh = shared.clone();
                    let name = self.name;
                    thread::spawn(move || {
                        for line in BufReader::new(stream).lines().map_while(Result::ok) {
                            handle_line(&sh, name, &line);
                        }
                    });
                }
                self.child = Some(child);
                self.started = now();
                self.restart_at = None;
            }
            Err(e) => {
                shared.agent_log(format!(
                    "cannot start {} ({}): {e}; retrying in {} s",
                    self.name, self.bin, self.backoff
                ));
                self.restart_at = Some(now() + self.backoff);
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
            }
        }
    }

    fn stop(&mut self, shared: &Shared) {
        if let Some(mut c) = self.child.take() {
            let pid = c.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
            for _ in 0..30 {
                if matches!(c.try_wait(), Ok(Some(_))) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
            shared.agent_log(format!("stopped {}", self.name));
        }
    }
}

/// Parses a console line from MMDVMHost or P25Gateway.
pub fn handle_line(shared: &Shared, name: &str, line: &str) {
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    shared.log(
        name,
        if line.starts_with(|c: char| c.is_ascii_uppercase()) && line.get(1..2) == Some(":") {
            line.to_string()
        } else {
            format!("{name}: {line}")
        },
    );

    if line.contains("Logged into the master successfully") {
        shared.set_link(Mode::Dmr, LinkState::Linked);
    } else if line.contains("Connection to the master has timed out")
        || line.contains("Login to the master has failed")
        || line.contains("master is closing down")
        || line.contains("Closing DMR Network")
    {
        shared.set_link(Mode::Dmr, LinkState::Reconnecting);
    }
    if name == "P25Gateway" || name == "NXDNGateway" {
        let mode = if name == "P25Gateway" {
            Mode::P25
        } else {
            Mode::Nxdn
        };
        if line.contains("inked to reflector") && !line.contains("Unlink") {
            shared.set_link(mode, LinkState::Linked);
        } else if line.contains("Unlinking")
            || line.contains("Unlinked")
            || line.contains("No response from")
        {
            shared.set_link(mode, LinkState::Reconnecting);
        }
    }
    if name == "DStarGateway" {
        let l = line.to_ascii_lowercase();
        if l.contains("connected to ircddb") && !l.contains("disconnected") {
            shared.set_link(Mode::DStar, LinkState::Linked);
        } else if l.contains("disconnected from ircddb") {
            shared.set_link(Mode::DStar, LinkState::Reconnecting);
        }
    }
    if let Some(idx) = line.find("description:") {
        shared.lock().modem_info = line[idx + "description:".len()..].trim().to_string();
    }
}

fn write_secret(path: &str, content: &str) -> std::io::Result<()> {
    std::fs::write(path, content)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

/// MIME types busybox httpd does not know by itself, for the map pages.
const MESHCORE_JSON: &str = "/run/dmrboot/meshcore.json";
const VIEWPIE_YAML: &str = "/run/dmrboot/viewpie.yaml";

const HTTPD_MIME: &str = ".json:application/json\n.geojson:application/json\n.js:application/javascript\n.css:text/css\n.svg:image/svg+xml\n.png:image/png\n.ico:image/x-icon\n";

/// The feeder ID PiAware wrote after its first login, if any.
pub fn cached_feeder_id() -> Option<String> {
    let s = std::fs::read_to_string(format!("{PIAWARE_CACHE}/feeder_id")).ok()?;
    let id = s.trim().to_string();
    dmrboot_core::roles::is_uuid(&id).then_some(id)
}

fn map_server(html: &str) -> Proc {
    Proc::with_args(
        "map",
        env("DMRBOOT_BUSYBOX", "/bin/busybox"),
        httpd_args(html),
    )
}

fn write_files(c: &DeviceConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(RUN_DIR)?;
    match c.role {
        DeviceRole::Mmdvm => {}
        DeviceRole::AnalogEndpoint => {
            return write_secret(ENDPOINT_TOML, &c.analog_endpoint.toml);
        }
        DeviceRole::Adsb => {
            std::fs::write(HTTPD_CONF, HTTPD_MIME)?;
            return std::fs::create_dir_all(READSB_DIR);
        }
        DeviceRole::CameraWall => {
            // With mistakes in it the file stays empty and viewpie says that
            // no wall is configured; the device page lists the mistakes.
            // A choice made on this Pi's own camera page comes first.
            let chosen = crate::camsetup::wall();
            let wall = chosen.as_ref().unwrap_or(&c.camwall);
            let yaml = dmrboot_core::camwall::yaml(wall).unwrap_or_default();
            return write_secret(VIEWPIE_YAML, &yaml);
        }
        DeviceRole::MeshcoreDisplay => {
            // Settings made on this Pi's own admin page come first.
            let json = serde_json::to_string(&crate::meshsetup::effective(&c.meshcore))
                .map_err(std::io::Error::other)?;
            return write_secret(MESHCORE_JSON, &json);
        }
        DeviceRole::FlightAware => {
            std::fs::write(HTTPD_CONF, HTTPD_MIME)?;
            std::fs::create_dir_all(DUMP1090_DIR)?;
            std::fs::create_dir_all(PIAWARE_CACHE)?;
            // Keep the ID PiAware was given unless the device page names one.
            let mut f = c.flightaware.clone();
            if f.feeder_id.trim().is_empty() {
                f.feeder_id = crate::supervisor::cached_feeder_id().unwrap_or_default();
            }
            return std::fs::write(PIAWARE_CONF, piaware_conf(&f));
        }
    }
    write_secret(MMDVM_INI, &mmdvm_ini(c))?;
    if c.display.kind != DisplayKind::None {
        write_secret(DISPLAY_INI, &display_ini(c))?;
    }
    if c.dmr.enabled {
        write_secret(DMRGW_INI, &dmr_gateway_ini(c))?;
    }
    if c.p25.enabled {
        write_secret(P25GW_INI, &p25_gateway_ini(c))?;
        std::fs::write(P25_HOSTS_JSON, p25_hosts_json(c))?;
        std::fs::write(P25_HOSTS_TXT, "")?;
    }
    if c.dstar.enabled {
        write_secret(DSTARGW_INI, &dstar_gateway_ini(c))?;
        std::fs::create_dir_all(DSTAR_HOSTS_DIR)?;
        std::fs::create_dir_all(format!("{DSTAR_HOSTS_DIR}/hostfiles.d"))?;
        // The reference list shipped in the image seeds the folder the
        // gateway keeps its downloaded lists in.
        let _ = std::fs::copy(
            "/usr/share/dstargateway.d/DStar_Hosts.json",
            format!("{DSTAR_HOSTS_DIR}/DStar_Hosts.json"),
        );
    }
    if c.nxdn.enabled {
        write_secret(NXDNGW_INI, &nxdn_gateway_ini(c))?;
        std::fs::write(NXDN_HOSTS_JSON, nxdn_hosts_json(c))?;
        std::fs::write(NXDN_HOSTS_TXT, "")?;
        let _ = std::fs::copy(
            "/usr/share/nxdngateway/NXDN.csv",
            format!("{RUN_DIR}/NXDN.csv"),
        );
    }
    let ids = format!("{RUN_DIR}/DMRIds.dat");
    if !Path::new(&ids).exists() {
        std::fs::write(ids, "")?;
    }
    Ok(())
}

fn procs_for(c: &DeviceConfig) -> Vec<Proc> {
    let mut v = Vec::new();
    match c.role {
        DeviceRole::Mmdvm => {}
        DeviceRole::AnalogEndpoint => {
            v.push(Proc::with_args(
                "analog-endpoint",
                env("DMRBOOT_ANALOG_ENDPOINT", "/usr/bin/analog-system-endpoint"),
                vec!["run".into(), "--config".into(), ENDPOINT_TOML.into()],
            ));
            return v;
        }
        DeviceRole::Adsb => {
            v.push(Proc::with_args(
                "readsb",
                env("DMRBOOT_READSB", "/usr/bin/readsb"),
                readsb_args(&c.adsb),
            ));
            v.push(map_server(TAR1090_HTML));
            return v;
        }
        DeviceRole::CameraWall => {
            v.push(Proc::with_args(
                "viewpie",
                env("DMRBOOT_VIEWPIE", "/usr/bin/viewpie"),
                vec!["--config".into(), VIEWPIE_YAML.into()],
            ));
            return v;
        }
        DeviceRole::MeshcoreDisplay => {
            v.push(Proc::with_args(
                "meshcore-display",
                env("DMRBOOT_MESHCORE_DISPLAY", "/usr/bin/meshcore-display"),
                vec!["--config".into(), MESHCORE_JSON.into()],
            ));
            return v;
        }
        DeviceRole::FlightAware => {
            v.push(Proc::with_args(
                "dump1090-fa",
                env("DMRBOOT_DUMP1090", "/usr/bin/dump1090-fa"),
                dump1090_args(&c.adsb),
            ));
            v.push(Proc::with_args(
                "piaware",
                env("DMRBOOT_PIAWARE", "/usr/bin/piaware"),
                vec![
                    "-plainlog".into(),
                    "-cachedir".into(),
                    PIAWARE_CACHE.into(),
                    "-statusfile".into(),
                    format!("{DUMP1090_DIR}/piaware-status.json"),
                ],
            ));
            v.push(map_server(SKYAWARE_HTML));
            return v;
        }
    }
    if !c.enabled_modes().is_empty() {
        v.push(Proc::new(
            "MMDVM-Host",
            env("DMRBOOT_MMDVMHOST", "/usr/bin/MMDVM-Host"),
            MMDVM_INI,
        ));
    }
    if c.dmr.enabled {
        v.push(Proc::new(
            "DMRGateway",
            env("DMRBOOT_DMRGATEWAY", "/usr/bin/DMRGateway"),
            DMRGW_INI,
        ));
    }
    if c.p25.enabled {
        v.push(Proc::new(
            "P25Gateway",
            env("DMRBOOT_P25GATEWAY", "/usr/bin/P25Gateway"),
            P25GW_INI,
        ));
    }
    if c.dstar.enabled {
        v.push(Proc::new(
            "DStarGateway",
            env("DMRBOOT_DSTARGATEWAY", "/usr/bin/dstargateway"),
            DSTARGW_INI,
        ));
    }
    if c.nxdn.enabled {
        v.push(Proc::new(
            "NXDNGateway",
            env("DMRBOOT_NXDNGATEWAY", "/usr/bin/NXDNGateway"),
            NXDNGW_INI,
        ));
    }
    // The screen is a convenience: it never counts towards link state or health.
    if c.display.kind != DisplayKind::None && !c.enabled_modes().is_empty() {
        v.push(Proc::new(
            "MMDVM-Display",
            env("DMRBOOT_MMDVMDISPLAY", "/usr/bin/MMDVM-Display"),
            DISPLAY_INI,
        ));
    }
    v
}

pub fn run(shared: Shared) {
    let mut current: Option<u64> = None;
    let mut procs: Vec<Proc> = Vec::new();
    let mut modem_retry = 0;
    let mut modem_error = String::new();
    loop {
        thread::sleep(Duration::from_secs(1));
        let (gen, paused, cfg) = {
            let g = shared.lock();
            (g.generation, g.paused, g.config.clone())
        };
        if paused {
            if !procs.is_empty() {
                for p in procs.iter_mut() {
                    p.stop(&shared);
                }
                procs.clear();
            }
            current = None;
            continue;
        }
        if current != Some(gen) {
            for p in procs.iter_mut() {
                p.stop(&shared);
            }
            procs.clear();
            current = Some(gen);
            let Some(cfg) = cfg.as_ref() else { continue };
            modem_retry = 0;
            modem_error.clear();
            {
                let mut g = shared.lock();
                g.modem_info.clear();
                g.modem_uart = if crate::modem::automatic(cfg) {
                    "Detecting".into()
                } else {
                    cfg.modem.port.clone()
                };
            }
            if let Err(e) = write_files(cfg) {
                shared.agent_log(format!("cannot write config files in {RUN_DIR}: {e}"));
                continue;
            }
            for m in [Mode::Dmr, Mode::P25, Mode::DStar, Mode::Nxdn] {
                let on = cfg.mode_enabled(m);
                shared.set_link(
                    m,
                    if on {
                        LinkState::Starting
                    } else {
                        LinkState::Disabled
                    },
                );
            }
            procs = procs_for(cfg);
            shared.agent_log(format!(
                "running modes: {}",
                cfg.enabled_modes()
                    .iter()
                    .map(|m| m.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }

        let dmr_link = shared.lock().links.get(&Mode::Dmr).map(|(l, _)| *l);
        let dmr_on = cfg.as_ref().is_some_and(|c| c.dmr.enabled);
        for p in procs.iter_mut() {
            if let Some(child) = p.child.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    p.child = None;
                    shared.agent_log(format!(
                        "{} exited ({status}); restarting in {} s",
                        p.name, p.backoff
                    ));
                    p.restart_at = Some(now() + p.backoff);
                    p.backoff = (p.backoff * 2).min(BACKOFF_MAX);
                    if p.name == "MMDVM-Host" || p.name == "DMRGateway" {
                        shared.set_link(
                            Mode::Dmr,
                            if dmr_on {
                                LinkState::Down
                            } else {
                                LinkState::Disabled
                            },
                        );
                    }
                    continue;
                }
                // Healthy for 10 minutes: reset the crash backoff.
                if now() - p.started > 600 {
                    p.backoff = BACKOFF_START;
                }
                if p.name == "DMRGateway"
                    && dmr_on
                    && dmr_link != Some(LinkState::Linked)
                    && now() - p.started > p.stuck_after
                {
                    shared.agent_log(format!(
                        "no DMR master login for {} s; restarting DMRGateway",
                        p.stuck_after
                    ));
                    p.stop(&shared);
                    p.stuck_after = (p.stuck_after * 2).min(STUCK_MAX);
                    p.restart_at = Some(now());
                } else if p.name == "DMRGateway" && dmr_link == Some(LinkState::Linked) {
                    p.stuck_after = STUCK_START;
                }
            }
            if p.child.is_none() && p.restart_at.is_some_and(|t| now() >= t) {
                if p.name == "MMDVM-Host" {
                    if let Some(c) = cfg.as_ref().filter(|c| crate::modem::automatic(c)) {
                        if now() < modem_retry {
                            continue;
                        }
                        match crate::modem::detect(c) {
                            Ok(port) => {
                                modem_error.clear();
                                shared.lock().modem_uart = port.display().to_string();
                                shared
                                    .agent_log(format!("MMDVM automatic UART: {}", port.display()));
                            }
                            Err(e) => {
                                shared.lock().modem_uart = e.clone();
                                if modem_error != e {
                                    shared.agent_log(format!("MMDVM automatic UART: {e}"));
                                    modem_error = e;
                                }
                                modem_retry = now() + 30;
                                continue;
                            }
                        }
                    }
                }
                p.start(&shared);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::Identity;
    use dmrboot_core::wire::BootSource;

    fn shared() -> Shared {
        Shared::new(
            Identity {
                serial: "9f3a21c7".into(),
                mac: String::new(),
                model: "pi4".into(),
                image_version: "dev".into(),
                boot_source: BootSource::Unknown,
                boot_slot: None,
            },
            String::new(),
            String::new(),
        )
    }

    #[test]
    fn parses_mmdvmhost_lines() {
        let s = shared();
        handle_line(&s, "MMDVM-Host", "M: 2026-12-06 09:00:00.000 MMDVM protocol version: 1, description: MMDVM_HS_Dual_Hat-v1.6.1");
        assert_eq!(s.lock().modem_info, "MMDVM_HS_Dual_Hat-v1.6.1");
        handle_line(
            &s,
            "DMRGateway",
            "M: 2026-12-06 09:00:01.000 Master, Logged into the master successfully",
        );
        assert_eq!(
            s.lock().links.get(&Mode::Dmr).map(|l| l.0),
            Some(LinkState::Linked)
        );
        handle_line(&s, "DMRGateway", "E: 2026-12-06 09:05:00.000 Master, Connection to the master has timed out, retrying connection");
        assert_eq!(
            s.lock().links.get(&Mode::Dmr).map(|l| l.0),
            Some(LinkState::Reconnecting)
        );
        handle_line(&s, "MMDVM-Host", "M: 2026-12-06 09:06:00.000 DMR Slot 2, received network voice header from N0CALL to TG 3100");
        assert_eq!(s.lock().outbox_logs.back().unwrap().program, "MMDVM-Host");
        handle_line(
            &s,
            "P25Gateway",
            "M: 2026-12-06 09:06:00.000 Statically linked to reflector 10100",
        );
        assert_eq!(
            s.lock().links.get(&Mode::P25).map(|l| l.0),
            Some(LinkState::Linked)
        );
        assert_eq!(s.lock().log.len(), 5);
    }
}
