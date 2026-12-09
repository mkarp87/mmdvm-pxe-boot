//! Reads a Pi-Star configuration backup (the files inside the zip from
//! Pi-Star's Backup/Restore page) into a device configuration.
//!
//! Only radio settings are taken: callsign, IDs, frequencies, modem, DMR,
//! P25 and screen. Wi-Fi, passwords of other services and anything this
//! system does not run are ignored and listed in the notes.

use std::collections::HashMap;

use crate::model::{DeviceConfig, DeviceRole, DisplayKind, ModemConnection, ModemProtocol};

/// One INI file: section -> key -> value (quotes removed).
pub type Ini = HashMap<String, HashMap<String, String>>;

pub fn parse_ini(text: &str) -> Ini {
    let mut out: Ini = HashMap::new();
    let mut section = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
            continue;
        }
        if l.starts_with('[') && l.ends_with(']') {
            section = l[1..l.len() - 1].trim().to_string();
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .unwrap_or(v);
            out.entry(section.clone())
                .or_default()
                .insert(k.trim().to_string(), v.to_string());
        }
    }
    out
}

/// The result of an import: the new configuration and what to tell the admin.
pub struct Imported {
    pub config: DeviceConfig,
    /// What was taken over.
    pub taken: Vec<String>,
    /// What was skipped or needs a look.
    pub notes: Vec<String>,
}

struct Get<'a>(&'a Ini);

impl Get<'_> {
    fn s(&self, sec: &str, key: &str) -> Option<&str> {
        self.0.get(sec)?.get(key).map(|s| s.as_str())
    }
    fn b(&self, sec: &str, key: &str) -> Option<bool> {
        self.s(sec, key).map(|v| v.trim() == "1")
    }
    fn n<T: std::str::FromStr>(&self, sec: &str, key: &str) -> Option<T> {
        self.s(sec, key)?.trim().parse().ok()
    }
}

/// `files` maps a file name in the backup (`mmdvmhost`, `dmrgateway`,
/// `p25gateway`, `hostname`) to its text. `base` is the device's current
/// configuration; settings the backup does not cover keep their values.
pub fn import(files: &HashMap<String, String>, base: &DeviceConfig) -> Result<Imported, String> {
    let mm = files
        .get("mmdvmhost")
        .ok_or("the backup has no mmdvmhost file; is this a Pi-Star configuration backup?")?;
    let ini = parse_ini(mm);
    if !ini.contains_key("General") || !ini.contains_key("Modem") {
        return Err("the mmdvmhost file has no [General] or [Modem] section".into());
    }
    let g = Get(&ini);
    let mut c = base.clone();
    let mut taken = Vec::new();
    let mut notes = Vec::new();

    c.role = DeviceRole::Mmdvm;

    if let Some(h) = files.get("hostname").map(|h| h.trim().to_ascii_lowercase()) {
        if crate::validate::valid_hostname(&h) {
            c.hostname = h;
            taken.push("hostname".into());
        }
    }

    // General and Info
    if let Some(v) = g.s("General", "Callsign") {
        c.general.callsign = v.trim().to_ascii_uppercase();
    }
    if let Some(v) = g.b("General", "Duplex") {
        c.general.duplex = v;
    }
    if let Some(v) = g.n("General", "Timeout") {
        c.general.timeout = v;
    }
    if let Some(v) = g.n("General", "RFModeHang") {
        c.general.mode_hang = v;
    }
    if let Some(v) = g.n("Info", "RXFrequency") {
        c.general.rx_frequency = v;
    }
    if let Some(v) = g.n("Info", "TXFrequency") {
        c.general.tx_frequency = v;
    }
    if let Some(v) = g.n("Info", "Power") {
        c.general.power = v;
    }
    if let Some(v) = g.n("Info", "Latitude") {
        c.general.latitude = v;
    }
    if let Some(v) = g.n("Info", "Longitude") {
        c.general.longitude = v;
    }
    if let Some(v) = g.n("Info", "Height") {
        c.general.height = v;
    }
    for (key, field) in [
        ("Location", &mut c.general.location),
        ("Description", &mut c.general.description),
        ("URL", &mut c.general.url),
    ] {
        if let Some(v) = g.s("Info", key) {
            *field = v.to_string();
        }
    }
    taken.push("callsign, frequencies, location".into());

    // Modem
    let m = &mut c.modem;
    if let Some(p) = g.s("Modem", "Port").or_else(|| g.s("Modem", "UARTPort")) {
        m.port = p.to_string();
        m.connection = if p.contains("ttyACM") || p.contains("ttyUSB") {
            ModemConnection::Usb
        } else {
            ModemConnection::Gpio
        };
    }
    if let Some(v) = g.n("Modem", "UARTSpeed").or_else(|| g.n("Modem", "Speed")) {
        m.speed = v;
    }
    if let Some(p) = g.s("Modem", "Protocol") {
        m.protocol = match p.trim().to_ascii_lowercase().as_str() {
            "i2c" => ModemProtocol::I2c,
            "udp" => ModemProtocol::Udp,
            _ => ModemProtocol::Uart,
        };
    }
    for (key, field) in [
        ("TXInvert", &mut m.tx_invert),
        ("RXInvert", &mut m.rx_invert),
        ("PTTInvert", &mut m.ptt_invert),
        ("UseCOSAsLockout", &mut m.use_cos_as_lockout),
        ("Trace", &mut m.trace),
        ("Debug", &mut m.debug),
    ] {
        if let Some(v) = g.b("Modem", key) {
            *field = v;
        }
    }
    for (key, field) in [
        ("TXDelay", &mut m.tx_delay),
        ("DMRDelay", &mut m.dmr_delay),
        ("RXLevel", &mut m.rx_level),
        ("TXLevel", &mut m.tx_level),
        ("RFLevel", &mut m.rf_level),
    ] {
        if let Some(v) = g.n("Modem", key) {
            *field = v;
        }
    }
    for (key, field) in [
        ("RXOffset", &mut m.rx_offset),
        ("TXOffset", &mut m.tx_offset),
        ("RXDCOffset", &mut m.rx_dc_offset),
        ("TXDCOffset", &mut m.tx_dc_offset),
    ] {
        if let Some(v) = g.n("Modem", key) {
            *field = v;
        }
    }
    let t = &mut m.tx_levels;
    for (key, field) in [
        ("CWIdTXLevel", &mut t.cw_id),
        ("D-StarTXLevel", &mut t.dstar),
        ("DMRTXLevel", &mut t.dmr),
        ("YSFTXLevel", &mut t.ysf),
        ("P25TXLevel", &mut t.p25),
        ("NXDNTXLevel", &mut t.nxdn),
        ("POCSAGTXLevel", &mut t.pocsag),
        ("FMTXLevel", &mut t.fm),
    ] {
        if let Some(v) = g.n("Modem", key) {
            *field = Some(v);
        }
    }
    m.rssi_mapping = g
        .s("Modem", "RSSIMappingFile")
        .is_some_and(|v| !v.trim().is_empty());
    taken.push("modem (port, inverts, offsets, levels, per-mode TX levels)".into());

    // DMR
    let d = &mut c.dmr;
    if let Some(v) = g.b("DMR", "Enable") {
        d.enabled = v;
    }
    // [DMR] Id is the full ID with the hotspot suffix; [General] Id the radio ID.
    if let Some(v) = g.n("DMR", "Id").or_else(|| g.n("General", "Id")) {
        d.id = v;
    }
    if let Some(v) = g.n("DMR", "ColorCode") {
        d.color_code = v;
    }
    for (key, field) in [
        ("Beacons", &mut d.beacons),
        ("EmbeddedLCOnly", &mut d.embedded_lc_only),
    ] {
        if let Some(v) = g.b("DMR", key) {
            *field = v;
        }
    }
    for (key, field) in [("CallHang", &mut d.call_hang), ("TXHang", &mut d.tx_hang)] {
        if let Some(v) = g.n("DMR", key) {
            *field = v;
        }
    }
    let net_type = g.s("DMR Network", "Type").unwrap_or("Direct");
    if net_type.eq_ignore_ascii_case("Gateway") {
        // Pi-Star talked to DMRGateway; take its first enabled network.
        let gw = files
            .get("dmrgateway")
            .map(|t| parse_ini(t))
            .unwrap_or_default();
        let gg = Get(&gw);
        let first = (1..=9).find(|i| gg.b(&format!("DMR Network {i}"), "Enabled") == Some(true));
        match first {
            Some(i) => {
                let sec = format!("DMR Network {i}");
                if let Some(a) = gg.s(&sec, "Address") {
                    d.master_address = a.to_string();
                }
                if let Some(p) = gg.n(&sec, "Port") {
                    d.master_port = p;
                }
                if let Some(p) = gg.s(&sec, "Password").filter(|p| !p.is_empty()) {
                    d.master_password = p.to_string();
                }
                let name = gg.s(&sec, "Name").unwrap_or("");
                notes.push(format!(
                    "Pi-Star used DMRGateway; took DMR Network {i} {name} as the master. Its talkgroup rewrite rules are not imported."
                ));
            }
            None => notes.push(
                "Pi-Star used DMRGateway with no network enabled; the DMR master was left as it was."
                    .into(),
            ),
        }
    } else {
        if let Some(a) = g
            .s("DMR Network", "Address")
            .or_else(|| g.s("DMR Network", "RemoteAddress"))
        {
            d.master_address = a.to_string();
        }
        if let Some(p) = g
            .n("DMR Network", "Port")
            .or_else(|| g.n("DMR Network", "RemotePort"))
        {
            d.master_port = p;
        }
        if let Some(p) = g.s("DMR Network", "Password").filter(|p| !p.is_empty()) {
            d.master_password = p.to_string();
        }
        if let Some(o) = g.s("DMR Network", "Options") {
            d.options = o.to_string();
        }
    }
    for (key, field) in [("Slot1", &mut d.slot1), ("Slot2", &mut d.slot2)] {
        if let Some(v) = g.b("DMR Network", key) {
            *field = v;
        }
    }
    taken.push("DMR (ID, color code, master address, port and password, slots)".into());

    // P25
    let p = &mut c.p25;
    if let Some(v) = g.b("P25", "Enable") {
        p.enabled = v;
    }
    if let Some(v) = g.n("P25", "NAC") {
        p.nac = v;
    }
    if let Some(v) = g.b("P25", "SelfOnly") {
        p.self_only = v;
    }
    if let Some(tg) = files
        .get("p25gateway")
        .map(|t| parse_ini(t))
        .and_then(|i| Get(&i).s("Network", "Static").map(str::to_string))
        .and_then(|s| {
            s.split(',')
                .next()
                .and_then(|x| x.trim().parse::<u32>().ok())
        })
    {
        p.talkgroup = tg;
        if p.enabled {
            notes.push(format!(
                "P25 talkgroup {tg} came from Pi-Star's host list; check the P25 reflector address and port."
            ));
        }
    }
    taken.push("P25 (NAC, talkgroup)".into());

    // Screen
    let disp = g
        .s("General", "Display")
        .unwrap_or("None")
        .trim()
        .to_string();
    let s = &mut c.display;
    match disp.as_str() {
        "Nextion" => {
            s.kind = DisplayKind::Nextion;
            let n = &mut s.nextion;
            if let Some(v) = g.s("Nextion", "Port") {
                n.port = v.to_string();
            }
            if let Some(v) = g.n("Nextion", "Brightness") {
                n.brightness = v;
            }
            if let Some(v) = g.n("Nextion", "IdleBrightness") {
                n.idle_brightness = v;
            }
            if let Some(v) = g.n("Nextion", "ScreenLayout") {
                n.screen_layout = v;
            }
            if let Some(v) = g.b("Nextion", "DisplayClock") {
                n.display_clock = v;
            }
            if let Some(v) = g.b("Nextion", "UTC") {
                n.utc = v;
            }
            taken.push("Nextion screen".into());
        }
        "TFT Serial" | "TFT Surenoo" => {
            s.kind = DisplayKind::TftSurenoo;
            if let Some(v) = g.s("TFT Serial", "Port") {
                s.tft.port = v.to_string();
            }
            if let Some(v) = g.n("TFT Serial", "Brightness") {
                s.tft.brightness = v;
            }
            taken.push("TFT screen".into());
        }
        "LCDproc" => {
            s.kind = DisplayKind::Lcdproc;
            taken.push("LCDproc screen".into());
        }
        "None" | "" => s.kind = DisplayKind::None,
        other => {
            s.kind = DisplayKind::None;
            notes.push(format!(
                "Pi-Star's {other} screen is not supported here; screen turned off."
            ));
        }
    }

    // Modes and services this system does not run.
    for (sec, name) in [
        ("D-Star", "D-Star"),
        ("System Fusion", "YSF"),
        ("NXDN", "NXDN"),
        ("POCSAG", "POCSAG"),
        ("FM", "FM"),
    ] {
        if g.b(sec, "Enable") == Some(true) {
            notes.push(format!(
                "{name} was on in Pi-Star but is not supported here yet; skipped."
            ));
        }
    }
    if g.b("CW Id", "Enable") == Some(true) {
        notes.push("CW ID was on in Pi-Star; it is not set here.".into());
    }
    notes.push(
        "Wi-Fi settings and other Pi-Star files are ignored (this OS is Ethernet only).".into(),
    );

    Ok(Imported {
        config: c,
        taken,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MMDVM: &str = "[General]\nCallsign=n0call\nId=1234567\nTimeout=240\nDuplex=1\nDisplay=Nextion\n\
[Info]\nRXFrequency=446000000\nTXFrequency=441000000\nLatitude=35.1\nLongitude=-76.6\nLocation=\"Somewhere, NC\"\n\
[Modem]\nPort=/dev/ttyAMA0\nTXInvert=1\nRXOffset=-50\nTXOffset=25\nRFLevel=100\nDMRTXLevel=55\nRSSIMappingFile=/usr/local/etc/RSSI.dat\n\
[DMR]\nEnable=1\nColorCode=3\nId=123456701\n[DMR Network]\nType=Direct\nAddress=192.0.2.10\nPort=62031\nPassword=secret1\nSlot1=0\nSlot2=1\n\
[P25]\nEnable=1\nNAC=293\n[System Fusion]\nEnable=1\n[Nextion]\nPort=modem\nBrightness=40\n";

    #[test]
    fn imports_a_pistar_backup() {
        let mut files = HashMap::new();
        files.insert("mmdvmhost".to_string(), MMDVM.to_string());
        files.insert("hostname".to_string(), "pi-star-test\n".to_string());
        files.insert(
            "p25gateway".to_string(),
            "[Network]\nStatic=10200,10201\n".to_string(),
        );
        let r = import(&files, &DeviceConfig::default()).unwrap();
        let c = r.config;
        assert_eq!(c.hostname, "pi-star-test");
        assert_eq!(c.general.callsign, "N0CALL");
        assert_eq!(c.general.rx_frequency, 446_000_000);
        assert_eq!(c.general.location, "Somewhere, NC");
        assert!(c.modem.tx_invert);
        assert_eq!((c.modem.rx_offset, c.modem.tx_offset), (-50, 25));
        assert_eq!(c.modem.tx_levels.dmr, Some(55));
        assert!(c.modem.rssi_mapping);
        assert_eq!(c.dmr.id, 123456701);
        assert_eq!(c.dmr.color_code, 3);
        assert_eq!(c.dmr.master_address, "192.0.2.10");
        assert_eq!(c.dmr.master_password, "secret1");
        assert!(!c.dmr.slot1 && c.dmr.slot2);
        assert_eq!(c.p25.nac, 293);
        assert_eq!(c.p25.talkgroup, 10200);
        assert_eq!(c.display.kind, DisplayKind::Nextion);
        assert_eq!(c.display.nextion.port, "modem");
        assert!(r.notes.iter().any(|n| n.contains("YSF")));
    }

    #[test]
    fn gateway_mode_uses_the_first_enabled_network() {
        let mut files = HashMap::new();
        files.insert(
            "mmdvmhost".to_string(),
            "[General]\nCallsign=N0CALL\n[Modem]\nPort=/dev/ttyACM0\n[DMR Network]\nType=Gateway\n"
                .to_string(),
        );
        files.insert(
            "dmrgateway".to_string(),
            "[DMR Network 1]\nEnabled=0\nAddress=192.0.2.1\n[DMR Network 2]\nEnabled=1\nName=Test\nAddress=192.0.2.2\nPort=62031\nPassword=pw\n".to_string(),
        );
        let r = import(&files, &DeviceConfig::default()).unwrap();
        assert_eq!(r.config.dmr.master_address, "192.0.2.2");
        assert_eq!(r.config.modem.connection, ModemConnection::Usb);
        assert!(import(&HashMap::new(), &DeviceConfig::default()).is_err());
    }
}
