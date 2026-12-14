//! Checks run before a device can be approved. `Error` blocks approval.

use std::net::Ipv4Addr;

use crate::model::{DeviceConfig, DeviceRole, DisplayKind, ModemProtocol};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub level: Level,
    pub message: String,
}

fn ok(v: &mut Vec<Check>, m: impl Into<String>) {
    v.push(Check {
        level: Level::Ok,
        message: m.into(),
    });
}
fn warn(v: &mut Vec<Check>, m: impl Into<String>) {
    v.push(Check {
        level: Level::Warn,
        message: m.into(),
    });
}
fn err(v: &mut Vec<Check>, m: impl Into<String>) {
    v.push(Check {
        level: Level::Error,
        message: m.into(),
    });
}

pub fn valid_hostname(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 63
        && h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !h.starts_with('-')
        && !h.ends_with('-')
}

fn parse_ip(s: &str) -> Option<Ipv4Addr> {
    s.trim().parse().ok()
}

fn mask_ok(m: Ipv4Addr) -> bool {
    let v = u32::from(m);
    v != 0 && v.leading_ones() + v.trailing_zeros() == 32
}

fn same_subnet(a: Ipv4Addr, b: Ipv4Addr, m: Ipv4Addr) -> bool {
    u32::from(a) & u32::from(m) == u32::from(b) & u32::from(m)
}

/// Amateur bands the modem boards are used on, in Hz (US-centric but generous).
fn freq_plausible(hz: u64) -> bool {
    (144_000_000..=148_000_000).contains(&hz)
        || (219_000_000..=225_000_000).contains(&hz)
        || (420_000_000..=450_000_000).contains(&hz)
        || (902_000_000..=928_000_000).contains(&hz)
}

/// `other_hostnames` are hostnames of every other device, for the uniqueness check.
pub fn check(c: &DeviceConfig, other_hostnames: &[String]) -> Vec<Check> {
    let mut v = Vec::new();

    if !valid_hostname(&c.hostname) {
        err(&mut v, "Hostname must be 1-63 letters, digits or hyphens, not starting or ending with a hyphen");
    } else if other_hostnames
        .iter()
        .any(|h| h.eq_ignore_ascii_case(&c.hostname))
    {
        err(
            &mut v,
            format!("Hostname {} is already used by another device", c.hostname),
        );
    } else {
        ok(&mut v, "Hostname is valid and unique");
    }

    if c.network.is_static() {
        match (
            parse_ip(&c.network.address),
            parse_ip(&c.network.netmask),
            parse_ip(&c.network.gateway),
        ) {
            (Some(a), Some(m), Some(g)) if mask_ok(m) => {
                if same_subnet(a, g, m) {
                    ok(
                        &mut v,
                        format!("Static address {a} and gateway {g} are on the same subnet"),
                    );
                } else {
                    err(
                        &mut v,
                        "Gateway is not on the same subnet as the static address",
                    );
                }
            }
            _ => err(
                &mut v,
                "Static address, netmask and gateway must all be valid IPv4 values",
            ),
        }
        if !c.network.dns.trim().is_empty() && parse_ip(&c.network.dns).is_none() {
            err(&mut v, "DNS must be an IPv4 address");
        }
        warn(
            &mut v,
            "Keep the static address outside the site router's DHCP pool",
        );
    } else {
        warn(&mut v, "No static address: the Pi stays on DHCP");
    }

    if c.role != DeviceRole::Mmdvm {
        check_role(c, &mut v);
        return v;
    }
    let modes = c.enabled_modes();
    if modes.is_empty() {
        err(
            &mut v,
            "Enable at least one mode (DMR, P25, D-STAR or NXDN)",
        );
    }

    let cs = c.general.callsign.trim();
    if cs.len() < 3 || cs.len() > 8 || !cs.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        err(&mut v, "Callsign must be 3-8 letters and digits");
    }
    if c.general.rx_frequency == 0 || c.general.tx_frequency == 0 {
        err(&mut v, "RX and TX frequencies are required");
    } else if !freq_plausible(c.general.rx_frequency) || !freq_plausible(c.general.tx_frequency) {
        warn(
            &mut v,
            "A frequency is outside the usual 2 m / 1.25 m / 70 cm / 33 cm ranges",
        );
    } else {
        ok(&mut v, "Frequencies are in range");
    }
    if c.general.duplex
        && c.general.rx_frequency == c.general.tx_frequency
        && c.general.rx_frequency != 0
    {
        warn(
            &mut v,
            "Duplex is on but RX and TX frequencies are the same",
        );
    }

    if c.dmr.enabled {
        // 7-digit radio IDs, or 8-9 digits with a hotspot/repeater suffix (ESSID).
        if !(1..=999_999_999).contains(&c.dmr.id) {
            err(&mut v, "DMR ID must be 1 to 9 digits");
        }
        if c.dmr.color_code > 15 {
            err(&mut v, "Color code must be 0-15");
        }
        if parse_ip(&c.dmr.master_address).is_none() {
            err(&mut v, "DMR master address must be an IP address (not a hostname), so DNS cannot block reconnects");
        }
        if c.dmr.master_password.is_empty() {
            err(&mut v, "DMR master password is required");
        }
        if !c.dmr.slot1 && !c.dmr.slot2 {
            err(&mut v, "Enable at least one DMR slot");
        }
        if !c.general.duplex && c.dmr.slot1 {
            warn(&mut v, "Simplex hotspots normally use slot 2 only");
        }
    }

    if c.p25.enabled {
        if c.p25.nac > 0xFFF {
            err(&mut v, "P25 NAC must be 000-FFF");
        }
        if c.p25.talkgroup == 0 || c.p25.talkgroup > 65_535 {
            err(&mut v, "P25 talkgroup must be 1-65535");
        }
        if parse_ip(&c.p25.reflector_address).is_none() {
            err(&mut v, "P25 reflector address must be an IP address");
        }
        warn(
            &mut v,
            "P25 needs modem firmware with P25 support; checked after first boot",
        );
    }

    if c.dstar.enabled {
        let m = c.dstar.module.trim();
        if m.len() != 1 || !m.chars().all(|ch| ch.is_ascii_alphabetic()) {
            err(&mut v, "D-STAR module must be one letter, A-Z");
        }
        if !c.dstar.reflector.trim().is_empty()
            && crate::ini::dstar_reflector(&c.dstar.reflector).is_none()
        {
            err(
                &mut v,
                "D-STAR reflector must look like REF001 C or XLX307 D",
            );
        }
        if c.dstar.ircddb_enabled {
            if c.dstar.ircddb_host.trim().is_empty() {
                err(&mut v, "ircDDB host is required when ircDDB is on");
            }
            if c.dstar.ircddb_password.is_empty() {
                warn(
                    &mut v,
                    "ircDDB without a password connects read-only, if the server allows it",
                );
            }
        }
        warn(
            &mut v,
            "D-STAR needs modem firmware with D-STAR support; checked after first boot",
        );
    }

    if c.nxdn.enabled {
        if c.nxdn.ran > 63 {
            err(&mut v, "NXDN RAN must be 0-63");
        }
        if c.nxdn.talkgroup == 0 || c.nxdn.talkgroup > 65_535 {
            err(&mut v, "NXDN talkgroup must be 1-65535");
        }
        if parse_ip(&c.nxdn.reflector_address).is_none() {
            err(&mut v, "NXDN reflector address must be an IP address");
        }
        warn(
            &mut v,
            "NXDN needs modem firmware with NXDN support; checked after first boot",
        );
    }

    check_modem(c, &mut v);
    check_display(c, &mut v);
    v
}

fn check_role(c: &DeviceConfig, v: &mut Vec<Check>) {
    match c.role {
        DeviceRole::Mmdvm => {}
        DeviceRole::AnalogEndpoint => {
            let t = c.analog_endpoint.toml.trim();
            if t.is_empty() {
                err(v, "The endpoint configuration is empty");
            } else if t.parse::<toml::Table>().is_err() {
                err(v, "The endpoint configuration is not valid TOML");
            } else {
                ok(v, "The endpoint configuration is valid TOML");
            }
            warn(
                v,
                "Set the repeater's own link-input time-out too: a hung Pi can leave PTT keyed",
            );
            warn(
                v,
                "Changes made in the endpoint's own web page are lost at reboot; keep the configuration here",
            );
        }
        DeviceRole::CameraWall => {
            let w = &c.camwall;
            // An empty list never blocks approval: the cameras can be picked
            // later on the Pi, at the site where they are.
            let empty = w.cameras.trim().is_empty() && w.custom_yaml.trim().is_empty();
            if empty && w.page_password.is_empty() {
                warn(
                    v,
                    "No cameras, and the Pi's camera page is off: set a camera page password to pick them on the Pi",
                );
            } else if empty {
                warn(v, "No cameras yet: pick them on the Pi's camera page");
            }
            match crate::camwall::yaml(&c.camwall) {
                Err(_) if empty => {}
                Ok(_) if !c.camwall.custom_yaml.trim().is_empty() => warn(
                    v,
                    "Using your own viewpie.yaml: it is only checked when the Pi starts it",
                ),
                Ok(_) => ok(v, "Cameras and layout are valid"),
                Err(errors) => {
                    for e in errors {
                        err(v, &e);
                    }
                }
            }
            if !c.network.wifi_ssid.is_empty() {
                warn(
                    v,
                    "Several camera streams over Wi-Fi can stutter; a cable is better",
                );
            }
        }
        DeviceRole::MeshcoreDisplay => {
            let m = &c.meshcore;
            let url = m.url.trim();
            if url.is_empty() {
                warn(
                    v,
                    "No RemoteTerm address: the Pi needs one in meshcore.conf on its card",
                );
            } else if !(url.starts_with("http://") || url.starts_with("https://")) {
                err(
                    v,
                    "The RemoteTerm address must start with http:// or https://",
                );
            } else {
                ok(v, "RemoteTerm address is set");
            }
            if !m.fingerprint.trim().is_empty()
                && crate::meshcore::parse_fingerprint(&m.fingerprint).is_none()
            {
                err(
                    v,
                    "The certificate fingerprint must be 64 hex digits (SHA-256)",
                );
            }
            if m.insecure {
                warn(
                    v,
                    "Certificate checking is off: anyone on the network can impersonate RemoteTerm",
                );
            } else if url.starts_with("https://") && m.fingerprint.trim().is_empty() {
                warn(
                    v,
                    "No certificate fingerprint yet: saving reads it from RemoteTerm",
                );
            }
            let n = &c.network;
            if !n.wifi_ssid.trim().is_empty() {
                if !(8..=63).contains(&n.wifi_psk.len()) {
                    err(v, "The Wi-Fi password must be 8 to 63 characters");
                }
                if n.wifi_country.trim().len() != 2 {
                    err(v, "Enter the two-letter Wi-Fi country code, for example US");
                }
            }
        }
        DeviceRole::Adsb | DeviceRole::FlightAware => {
            let a = &c.adsb;
            if !(-90.0..=90.0).contains(&a.latitude) || !(-180.0..=180.0).contains(&a.longitude) {
                err(v, "Latitude must be -90 to 90 and longitude -180 to 180");
            } else if a.latitude == 0.0 && a.longitude == 0.0 {
                err(v, "Enter the antenna position; aggregators need it");
            }
            if !a.gain.trim().is_empty() && a.gain.trim().parse::<f64>().is_err() {
                err(v, "Gain must be a number in dB, or empty for automatic");
            }
            if c.role == DeviceRole::FlightAware {
                let id = c.flightaware.feeder_id.trim();
                if id.is_empty() {
                    warn(
                        v,
                        "No feeder ID yet: PiAware gets one at first login and the Pi saves it here; then claim it on flightaware.com",
                    );
                } else if !crate::roles::is_uuid(id) {
                    err(
                        v,
                        "The feeder ID must look like 01234567-89ab-cdef-0123-456789abcdef",
                    );
                }
                warn(
                    v,
                    "Needs an RTL-SDR dongle and a boot image built with FlightAware PiAware",
                );
            } else {
                if !(a.feed_adsb_lol || a.feed_adsb_fi || a.feed_airplanes_live) {
                    warn(
                        v,
                        "No aggregator is selected; the receiver only serves local clients",
                    );
                }
                warn(
                    v,
                    "Needs an RTL-SDR dongle. Feeds go to the open aggregators, not FlightAware",
                );
            }
        }
    }
}

fn check_modem(c: &DeviceConfig, v: &mut Vec<Check>) {
    let m = &c.modem;
    let t = &m.tx_levels;
    for (name, level) in [
        ("RXLevel", Some(m.rx_level)),
        ("TXLevel", Some(m.tx_level)),
        ("RFLevel", Some(m.rf_level)),
        ("CWIdTXLevel", t.cw_id),
        ("D-StarTXLevel", t.dstar),
        ("DMRTXLevel", t.dmr),
        ("YSFTXLevel", t.ysf),
        ("P25TXLevel", t.p25),
        ("NXDNTXLevel", t.nxdn),
        ("POCSAGTXLevel", t.pocsag),
        ("FMTXLevel", t.fm),
    ] {
        if level.is_some_and(|l| l > 100) {
            err(v, format!("{name} must be 0-100"));
        }
    }
    if m.tx_delay > 1000 {
        err(v, "TXDelay must be 0-1000");
    }
    if !(-127..=127).contains(&m.rx_dc_offset) || !(-127..=127).contains(&m.tx_dc_offset) {
        err(v, "RXDCOffset and TXDCOffset must be -127 to 127");
    }
    match m.protocol {
        ModemProtocol::Uart => {
            if m.port.trim().is_empty() {
                err(v, "Modem serial port is required");
            }
        }
        ModemProtocol::I2c => {
            if m.i2c_port.trim().is_empty() {
                err(v, "Modem I2C port is required");
            }
            warn(
                v,
                "An I2C modem needs I2C turned on and a kernel with I2C; not tested on real hardware",
            );
        }
        ModemProtocol::Udp => {
            if parse_ip(&m.modem_address).is_none() || parse_ip(&m.local_address).is_none() {
                err(v, "UDP modem and local addresses must be IPv4 addresses");
            }
            if m.modem_port == 0 || m.local_port == 0 {
                err(v, "UDP modem and local ports must be 1-65535");
            }
        }
    }
}

fn check_display(c: &DeviceConfig, v: &mut Vec<Check>) {
    let d = &c.display;
    let modem_port = c.modem.port.trim();
    let serial_clash = |port: &str| {
        c.modem.protocol == ModemProtocol::Uart && !port.is_empty() && port == modem_port
    };
    match d.kind {
        DisplayKind::None => {}
        DisplayKind::Nextion => {
            let n = &d.nextion;
            let port = n.port.trim();
            if port.is_empty() {
                err(v, "Nextion port is required (a serial device, or modem)");
            } else if serial_clash(port) {
                err(v, "The Nextion screen cannot use the modem's serial port");
            }
            if ![0, 2, 3].contains(&n.screen_layout) {
                err(
                    v,
                    "Nextion screen layout must be 0 (G4KLX), 2 (ON7LDS) or 3 (ON7LDS DIY)",
                );
            }
            if n.brightness > 100 || n.idle_brightness > 100 {
                err(v, "Nextion brightness must be 0-100");
            }
            if port != "modem" && ![9600, 19200, 38400, 57600, 115200].contains(&n.speed) {
                warn(v, "Nextion speed is not a usual value (9600 or 115200)");
            }
            warn(
                v,
                "The screen needs MMDVM-Display, which is in images built from this version on",
            );
        }
        DisplayKind::TftSurenoo => {
            let t = &d.tft;
            if t.port.trim().is_empty() {
                err(v, "TFT port is required (a serial device, or modem)");
            } else if serial_clash(t.port.trim()) {
                err(v, "The TFT screen cannot use the modem's serial port");
            }
            if t.brightness > 100 {
                err(v, "TFT brightness must be 0-100");
            }
        }
        DisplayKind::Lcdproc => {
            if d.lcdproc.address.trim().is_empty() || d.lcdproc.port == 0 {
                err(v, "LCDproc needs a server address and port");
            }
        }
        DisplayKind::FrameBuffer => {
            let f = &d.framebuffer;
            if f.device.trim().is_empty() {
                err(v, "Framebuffer device is required, like /dev/fb0");
            }
            if ![0, 90, 180, 270].contains(&f.rotation) {
                err(v, "Framebuffer rotation must be 0, 90, 180 or 270");
            }
            if f.brightness > 100 || f.idle_brightness > 100 {
                err(v, "Framebuffer brightness must be 0-100");
            }
        }
    }
}

pub fn has_errors(v: &[Check]) -> bool {
    v.iter().any(|c| c.level == Level::Error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> DeviceConfig {
        let mut c = DeviceConfig {
            hostname: "n0call-hilltop".into(),
            ..Default::default()
        };
        c.network.address = "192.0.2.41".into();
        c.network.netmask = "255.255.255.0".into();
        c.network.gateway = "192.0.2.1".into();
        c.general.callsign = "N0CALL".into();
        c.general.rx_frequency = 439_000_000;
        c.general.tx_frequency = 444_000_000;
        c.dmr.id = 9999001;
        c.dmr.master_address = "203.0.113.10".into();
        c.dmr.master_password = "pw".into();
        c
    }

    #[test]
    fn modem_settings_are_checked() {
        let mut c = good();
        c.modem.tx_levels.dmr = Some(150);
        assert!(has_errors(&check(&c, &[])));
        let mut c = good();
        c.modem.protocol = ModemProtocol::Udp;
        c.modem.modem_address = "not-an-ip".into();
        assert!(has_errors(&check(&c, &[])));
        c.modem.modem_address = "192.0.2.100".into();
        assert!(!has_errors(&check(&c, &[])));
        let mut c = good();
        c.modem.tx_delay = 5000;
        assert!(has_errors(&check(&c, &[])));
    }

    #[test]
    fn screen_settings_are_checked() {
        let mut c = good();
        c.display.kind = DisplayKind::Nextion;
        c.display.nextion.port = c.modem.port.clone();
        assert!(has_errors(&check(&c, &[])), "same serial port as the modem");
        c.display.nextion.port = "/dev/ttyUSB1".into();
        assert!(!has_errors(&check(&c, &[])));
        c.display.nextion.screen_layout = 7;
        assert!(has_errors(&check(&c, &[])));
        let mut c = good();
        c.display.kind = DisplayKind::None;
        assert!(!has_errors(&check(&c, &[])));
    }

    #[test]
    fn other_roles_skip_the_radio_checks() {
        let mut c = DeviceConfig {
            hostname: "adsb1".into(),
            role: DeviceRole::Adsb,
            ..Default::default()
        };
        assert!(has_errors(&check(&c, &[])), "position missing");
        c.adsb.latitude = 35.0;
        c.adsb.longitude = -78.0;
        assert!(!has_errors(&check(&c, &[])));
        c.role = DeviceRole::AnalogEndpoint;
        assert!(has_errors(&check(&c, &[])), "empty toml");
        c.analog_endpoint.toml = "site_name = \"x\"\n".into();
        assert!(!has_errors(&check(&c, &[])));
        c.analog_endpoint.toml = "site_name = ".into();
        assert!(has_errors(&check(&c, &[])), "bad toml");
    }

    #[test]
    fn good_config_passes() {
        assert!(!has_errors(&check(&good(), &[])));
    }

    #[test]
    fn duplicate_hostname_fails() {
        assert!(has_errors(&check(&good(), &["N0CALL-HILLTOP".into()])));
    }

    #[test]
    fn hostname_rules() {
        assert!(valid_hostname("w0pine-summit"));
        assert!(!valid_hostname("-bad"));
        assert!(!valid_hostname("bad_name"));
        assert!(!valid_hostname(""));
    }

    #[test]
    fn no_modes_fails() {
        let mut c = good();
        c.dmr.enabled = false;
        assert!(has_errors(&check(&c, &[])));
    }

    #[test]
    fn gateway_off_subnet_fails() {
        let mut c = good();
        c.network.gateway = "198.51.100.1".into();
        assert!(has_errors(&check(&c, &[])));
    }

    #[test]
    fn master_hostname_rejected() {
        let mut c = good();
        c.dmr.master_address = "master.example.org".into();
        assert!(has_errors(&check(&c, &[])));
    }

    #[test]
    fn camera_viewer_needs_no_cameras_to_be_approved() {
        let mut c = DeviceConfig {
            role: DeviceRole::CameraWall,
            hostname: "cams".into(),
            ..Default::default()
        };
        assert!(!has_errors(&check(&c, &[])));
        c.camwall.page_password = "salt$hash".into();
        assert!(!has_errors(&check(&c, &[])));
        // A list that is filled in is still checked.
        c.camwall.cameras = "porch http://wrong".into();
        assert!(has_errors(&check(&c, &[])));
    }
}
