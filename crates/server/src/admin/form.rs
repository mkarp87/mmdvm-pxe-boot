//! The device settings form (used by the device editor and the defaults
//! template): rendering from a [`DeviceConfig`] and parsing back.

use dmrboot_core::camwall::WallScreen;
use std::collections::HashMap;

use dmrboot_core::profiles::BoardProfile;
use dmrboot_core::{
    DeviceConfig, DeviceRole, DisplayKind, ModemConnection, ModemProtocol, UartOverlay,
};
use maud::{html, Markup};

pub type FormMap = HashMap<String, String>;

pub fn hz_to_mhz(hz: u64) -> String {
    if hz == 0 {
        return String::new();
    }
    format!("{}.{:06}", hz / 1_000_000, hz % 1_000_000)
}

/// "439.0125" -> 439012500. Integer arithmetic, no float rounding.
pub fn mhz_to_hz(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return Some(0);
    }
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    if !int.chars().all(|c| c.is_ascii_digit())
        || !frac.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 6
    {
        return None;
    }
    let int: u64 = if int.is_empty() { 0 } else { int.parse().ok()? };
    let frac: u64 = format!("{frac:0<6}").parse().ok()?;
    Some(int * 1_000_000 + frac)
}

struct Parser<'a> {
    f: &'a FormMap,
    errors: Vec<String>,
}

impl<'a> Parser<'a> {
    fn s(&self, k: &str) -> String {
        self.f
            .get(k)
            .map(|v| v.trim().to_string())
            .unwrap_or_default()
    }
    fn b(&self, k: &str) -> bool {
        self.f
            .get(k)
            .is_some_and(|v| v == "on" || v == "1" || v == "true")
    }
    fn n<T: std::str::FromStr>(&mut self, k: &str, label: &str, keep: T) -> T {
        let v = self.s(k);
        if v.is_empty() {
            return keep;
        }
        match v.parse() {
            Ok(x) => x,
            Err(_) => {
                self.errors
                    .push(format!("{label}: {v:?} is not a valid number"));
                keep
            }
        }
    }
    /// An optional number: empty clears it.
    fn opt<T: std::str::FromStr>(&mut self, k: &str, label: &str, keep: Option<T>) -> Option<T> {
        let v = self.s(k);
        if v.is_empty() {
            return None;
        }
        match v.parse() {
            Ok(x) => Some(x),
            Err(_) => {
                self.errors
                    .push(format!("{label}: {v:?} is not a valid number"));
                keep
            }
        }
    }
    /// A hex byte such as `0x22` or `22`.
    fn hex8(&mut self, k: &str, label: &str, keep: u8) -> u8 {
        let v = self.s(k);
        if v.is_empty() {
            return keep;
        }
        match u8::from_str_radix(v.trim_start_matches("0x").trim_start_matches("0X"), 16) {
            Ok(x) => x,
            Err(_) => {
                self.errors
                    .push(format!("{label}: {v:?} must be a hex byte, like 0x22"));
                keep
            }
        }
    }
}

/// Parses the form over `existing`. An empty password field keeps the current
/// password. Returns the new config and any parse errors.
pub fn parse(f: &FormMap, existing: &DeviceConfig, template: bool) -> (DeviceConfig, Vec<String>) {
    let mut p = Parser {
        f,
        errors: Vec::new(),
    };
    let mut c = existing.clone();

    if !template {
        c.hostname = p.s("hostname").to_ascii_lowercase();
        c.network.address = p.s("net_address");
    }
    c.network.netmask = p.s("net_netmask");
    c.network.gateway = p.s("net_gateway");
    c.network.dns = p.s("net_dns");
    c.network.ntp = p.s("net_ntp");
    // A post from an older form leaves the display settings as they were.
    if p.f.contains_key("mc_url") {
        c.meshcore.url = p.s("mc_url").trim_end_matches('/').to_string();
        c.meshcore.username = p.s("mc_username");
        let pw = p.s("mc_password");
        if !pw.is_empty() {
            c.meshcore.password = pw;
        }
        // No user name means no login, so drop the stored password with it.
        if c.meshcore.username.is_empty() {
            c.meshcore.password.clear();
        }
        c.meshcore.fingerprint = p.s("mc_fingerprint");
        c.meshcore.insecure = p.b("mc_insecure");
        c.meshcore.show_direct = p.b("mc_show_direct");
        c.meshcore.timezone = p.s("mc_timezone");
        c.meshcore.activity_minutes = match p.s("mc_activity_minutes").parse::<u32>() {
            Ok(m) if [15, 30, 60, 120, 240, 480].contains(&m) => m,
            _ => 15,
        };
        c.meshcore.text_size = match p.s("mc_text_size").as_str() {
            s @ ("small" | "smaller") => s.to_string(),
            _ => "normal".to_string(),
        };
    }
    if p.f.contains_key("cw_cameras") {
        let w = &mut c.camwall;
        let text = |p: &Parser, k: &str| p.s(k).replace('\r', "");
        w.cameras = text(&p, "cw_cameras");
        for (n, screen) in [&mut w.screen1, &mut w.screen2].into_iter().enumerate() {
            let n = n + 1;
            screen.connector = p.s(&format!("cw_connector{n}"));
            screen.mode = p.s(&format!("cw_mode{n}"));
            screen.layout = text(&p, &format!("cw_layout{n}"));
            screen.tiles = text(&p, &format!("cw_tiles{n}"));
        }
        for (key, target) in [
            ("cw_rotation", &mut w.rotation_interval),
            ("cw_spacing", &mut w.spacing),
        ] {
            let v = p.s(key);
            match v.parse() {
                Ok(v) => *target = v,
                Err(_) => p
                    .errors
                    .push(format!("Camera wall: {v:?} is not a whole number")),
            }
        }
        w.background = p.s("cw_background");
        w.pause_off_screen = p.b("cw_pause");
        w.custom_yaml = text(&p, "cw_yaml");
        // Only the hash is kept; an empty box keeps the one already set.
        let typed = p.s("cw_page_password");
        if p.b("cw_page_off") {
            w.page_password.clear();
        } else if !typed.is_empty() {
            if typed.len() < 8 {
                p.errors
                    .push("The camera page password needs 8 characters or more".into());
            } else {
                let salt = super::auth::random_code(16);
                w.page_password = dmrboot_core::camwall::hash_password(&salt, &typed);
            }
        }
    }
    if p.f.contains_key("wifi_ssid") {
        c.network.wifi_ssid = p.s("wifi_ssid");
        // Spaces can be part of a Wi-Fi password, so it is not trimmed.
        if let Some(psk) = p.f.get("wifi_psk").filter(|v| !v.is_empty()) {
            c.network.wifi_psk = psk.clone();
        }
        c.network.wifi_country = p.s("wifi_country").to_ascii_uppercase();
        if c.network.wifi_ssid.is_empty() {
            c.network.wifi_psk.clear();
        }
    }

    // Card boot order (Pi 3B+): empty follows the site's order.
    if !template && p.f.contains_key("boot_order") {
        let o = p.s("boot_order");
        c.boot_order = if o.trim().is_empty() {
            String::new()
        } else {
            dmrboot_core::sdcard::normalize_boot_order(&o)
        };
    }

    // The Pi's own admin page: only the hash is kept; an empty box keeps the
    // one already set.
    if !template && p.f.contains_key("admin_password") {
        let typed = p.s("admin_password");
        if p.b("admin_page_off") {
            c.admin_password.clear();
        } else if !typed.is_empty() {
            if typed.len() < 8 {
                p.errors
                    .push("The local page password needs 8 characters or more".into());
            } else {
                let salt = super::auth::random_code(16);
                c.admin_password = dmrboot_core::camwall::hash_password(&salt, &typed);
            }
        }
    }

    // Role settings: a post from an older form leaves them as they were.
    if p.f.contains_key("role") {
        c.role = DeviceRole::parse(&p.s("role")).unwrap_or(existing.role);
        c.analog_endpoint.toml =
            p.f.get("endpoint_toml")
                .map(|v| v.replace("\r\n", "\n"))
                .unwrap_or_default();
        let a = &existing.adsb;
        c.adsb.latitude = p.n("adsb_lat", "Latitude", a.latitude);
        c.adsb.longitude = p.n("adsb_lon", "Longitude", a.longitude);
        c.adsb.altitude_m = p.n("adsb_alt", "Antenna height", a.altitude_m);
        c.adsb.gain = p.s("adsb_gain");
        c.adsb.ppm = p.n("adsb_ppm", "PPM", a.ppm);
        c.adsb.device = p.s("adsb_device");
        c.adsb.feed_adsb_lol = p.b("feed_adsb_lol");
        c.adsb.feed_adsb_fi = p.b("feed_adsb_fi");
        c.adsb.feed_airplanes_live = p.b("feed_airplanes_live");
        c.flightaware.feeder_id = p.s("fa_feeder_id").to_ascii_lowercase();
        c.flightaware.mlat = p.b("fa_mlat");
        c.flightaware.mlat_results = p.b("fa_mlat_results");
    }

    let m = &existing.modem;
    c.modem.connection = if p.s("modem_connection") == "usb" {
        ModemConnection::Usb
    } else {
        ModemConnection::Gpio
    };
    c.modem.port = p.s("modem_port");
    c.modem.speed = p.n("modem_speed", "UART speed", m.speed);
    c.modem.overlay = match p.s("modem_overlay").as_str() {
        "miniuart-bt" => UartOverlay::MiniuartBt,
        "none" => UartOverlay::None,
        _ => UartOverlay::DisableBt,
    };
    c.modem.profile = p.s("modem_profile");
    c.modem.tx_invert = p.b("tx_invert");
    c.modem.rx_invert = p.b("rx_invert");
    c.modem.ptt_invert = p.b("ptt_invert");
    c.modem.tx_delay = p.n("tx_delay", "TX delay", m.tx_delay);
    c.modem.rx_offset = p.n("rx_offset", "RX offset", m.rx_offset);
    c.modem.tx_offset = p.n("tx_offset", "TX offset", m.tx_offset);
    c.modem.dmr_delay = p.n("dmr_delay", "DMR delay", m.dmr_delay);
    c.modem.rx_level = p.n("rx_level", "RX level", m.rx_level);
    c.modem.tx_level = p.n("tx_level", "TX level", m.tx_level);
    c.modem.rf_level = p.n("rf_level", "RF level", m.rf_level);
    c.modem.rx_dc_offset = p.n("rx_dc_offset", "RX DC offset", m.rx_dc_offset);
    c.modem.tx_dc_offset = p.n("tx_dc_offset", "TX DC offset", m.tx_dc_offset);
    // Newer fields: a post from an older form leaves them as they were.
    if p.f.contains_key("modem_protocol") {
        c.modem.protocol = match p.s("modem_protocol").as_str() {
            "i2c" => ModemProtocol::I2c,
            "udp" => ModemProtocol::Udp,
            _ => ModemProtocol::Uart,
        };
        c.modem.i2c_port = p.s("i2c_port");
        c.modem.i2c_address = p.hex8("i2c_address", "I2C address", m.i2c_address);
        c.modem.modem_address = p.s("udp_modem_address");
        c.modem.modem_port = p.n("udp_modem_port", "UDP modem port", m.modem_port);
        c.modem.local_address = p.s("udp_local_address");
        c.modem.local_port = p.n("udp_local_port", "UDP local port", m.local_port);
        let t = &m.tx_levels;
        c.modem.tx_levels.cw_id = p.opt("txl_cw_id", "CWIdTXLevel", t.cw_id);
        c.modem.tx_levels.dstar = p.opt("txl_dstar", "D-StarTXLevel", t.dstar);
        c.modem.tx_levels.dmr = p.opt("txl_dmr", "DMRTXLevel", t.dmr);
        c.modem.tx_levels.ysf = p.opt("txl_ysf", "YSFTXLevel", t.ysf);
        c.modem.tx_levels.p25 = p.opt("txl_p25", "P25TXLevel", t.p25);
        c.modem.tx_levels.nxdn = p.opt("txl_nxdn", "NXDNTXLevel", t.nxdn);
        c.modem.tx_levels.pocsag = p.opt("txl_pocsag", "POCSAGTXLevel", t.pocsag);
        c.modem.tx_levels.fm = p.opt("txl_fm", "FMTXLevel", t.fm);
        c.modem.use_cos_as_lockout = p.b("use_cos");
        c.modem.rssi_mapping = p.b("rssi_mapping");
        c.modem.trace = p.b("modem_trace");
        c.modem.debug = p.b("modem_debug");
    }

    if p.f.contains_key("display_kind") {
        let d = &existing.display;
        c.display.kind = DisplayKind::parse(&p.s("display_kind"));
        c.display.temperature_in_f = p.b("disp_temp_f");
        c.display.date_format = p.s("disp_date_format");
        c.display.time_format = p.s("disp_time_format");
        let n = &d.nextion;
        c.display.nextion.port = p.s("nx_port");
        c.display.nextion.speed = p.n("nx_speed", "Nextion speed", n.speed);
        c.display.nextion.brightness = p.n("nx_brightness", "Nextion brightness", n.brightness);
        c.display.nextion.display_clock = p.b("nx_clock");
        c.display.nextion.utc = p.b("nx_utc");
        c.display.nextion.screen_layout = p.n("nx_layout", "Nextion layout", n.screen_layout);
        c.display.nextion.idle_brightness = p.n(
            "nx_idle_brightness",
            "Nextion idle brightness",
            n.idle_brightness,
        );
        c.display.nextion.sleep_when_idle =
            p.n("nx_sleep", "Nextion sleep when idle", n.sleep_when_idle);
        let t = &d.tft;
        c.display.tft.port = p.s("tft_port");
        c.display.tft.brightness = p.n("tft_brightness", "TFT brightness", t.brightness);
        c.display.tft.screen_layout = p.n("tft_layout", "TFT layout", t.screen_layout);
        let l = &d.lcdproc;
        c.display.lcdproc.address = p.s("lcd_address");
        c.display.lcdproc.port = p.n("lcd_port", "LCDproc port", l.port);
        c.display.lcdproc.local_port = p.opt("lcd_local_port", "LCDproc local port", l.local_port);
        c.display.lcdproc.dim_on_idle = p.b("lcd_dim");
        c.display.lcdproc.display_clock = p.b("lcd_clock");
        c.display.lcdproc.utc = p.b("lcd_utc");
        let f = &d.framebuffer;
        c.display.framebuffer.device = p.s("fb_device");
        c.display.framebuffer.brightness =
            p.n("fb_brightness", "Framebuffer brightness", f.brightness);
        c.display.framebuffer.idle_brightness = p.n(
            "fb_idle_brightness",
            "Framebuffer idle brightness",
            f.idle_brightness,
        );
        c.display.framebuffer.idle_timeout = p.n(
            "fb_idle_timeout",
            "Framebuffer idle timeout",
            f.idle_timeout,
        );
        c.display.framebuffer.rotation = p.n("fb_rotation", "Framebuffer rotation", f.rotation);
    }

    let g = &existing.general;
    c.general.callsign = p.s("callsign").to_ascii_uppercase();
    c.general.duplex = p.s("duplex") != "0";
    match mhz_to_hz(&p.s("rx_freq")) {
        Some(v) => c.general.rx_frequency = v,
        None => p
            .errors
            .push("RX frequency must be in MHz, like 439.000000".into()),
    }
    match mhz_to_hz(&p.s("tx_freq")) {
        Some(v) => c.general.tx_frequency = v,
        None => p
            .errors
            .push("TX frequency must be in MHz, like 444.000000".into()),
    }
    c.general.power = p.n("power", "Power", g.power);
    c.general.latitude = p.n("latitude", "Latitude", g.latitude);
    c.general.longitude = p.n("longitude", "Longitude", g.longitude);
    c.general.height = p.n("height", "Height", g.height);
    c.general.location = p.s("location");
    c.general.description = p.s("description");
    c.general.url = p.s("url");
    c.general.timeout = p.n("timeout", "Timeout", g.timeout);
    c.general.mode_hang = p.n("mode_hang", "Mode hang", g.mode_hang);

    let d = &existing.dmr;
    c.dmr.enabled = p.b("dmr_enabled");
    c.dmr.id = p.n("dmr_id", "DMR ID", d.id);
    c.dmr.color_code = p.n("dmr_cc", "Color code", d.color_code);
    c.dmr.master_address = p.s("dmr_master");
    c.dmr.master_port = p.n("dmr_port", "DMR master port", d.master_port);
    let pw = p.f.get("dmr_password").cloned().unwrap_or_default();
    if p.b("dmr_generate") {
        c.dmr.master_password = super::auth::random_code(20);
    } else if !pw.is_empty() {
        c.dmr.master_password = pw;
    } else if let Some(imp) = p.f.get("dmr_password_import").filter(|v| !v.is_empty()) {
        // Read from a Pi-Star backup on the previous page.
        c.dmr.master_password = imp.clone();
    }
    c.dmr.options = p.s("dmr_options");
    c.dmr.slot1 = p.b("dmr_slot1");
    c.dmr.slot2 = p.b("dmr_slot2");
    c.dmr.beacons = p.b("dmr_beacons");
    c.dmr.embedded_lc_only = p.b("dmr_elc");

    let pp = &existing.p25;
    c.p25.enabled = p.b("p25_enabled");
    let nac = p.s("p25_nac");
    if !nac.is_empty() {
        match u16::from_str_radix(nac.trim_start_matches("0x"), 16) {
            Ok(v) => c.p25.nac = v,
            Err(_) => p.errors.push(format!("NAC {nac:?} must be hex, like 293")),
        }
    }
    c.p25.talkgroup = p.n("p25_tg", "P25 talkgroup", pp.talkgroup);
    c.p25.reflector_address = p.s("p25_address");
    c.p25.reflector_port = p.n("p25_port", "P25 reflector port", pp.reflector_port);
    c.p25.self_only = p.b("p25_self_only");

    let ds = &existing.dstar;
    c.dstar.enabled = p.b("dstar_enabled");
    c.dstar.module = p.s("dstar_module");
    c.dstar.reflector = p.s("dstar_reflector");
    c.dstar.self_only = p.b("dstar_self_only");
    c.dstar.ircddb_enabled = p.b("dstar_irc");
    c.dstar.ircddb_host = p.s("dstar_irc_host");
    c.dstar.ircddb_username = p.s("dstar_irc_user");
    let irc_pw = p.s("dstar_irc_password");
    c.dstar.ircddb_password = if irc_pw.is_empty() {
        ds.ircddb_password.clone()
    } else {
        irc_pw
    };

    let nx = &existing.nxdn;
    c.nxdn.enabled = p.b("nxdn_enabled");
    c.nxdn.ran = p.n("nxdn_ran", "NXDN RAN", nx.ran);
    c.nxdn.talkgroup = p.n("nxdn_tg", "NXDN talkgroup", nx.talkgroup);
    c.nxdn.reflector_address = p.s("nxdn_address");
    c.nxdn.reflector_port = p.n("nxdn_port", "NXDN reflector port", nx.reflector_port);
    c.nxdn.self_only = p.b("nxdn_self_only");

    (c, p.errors)
}

fn text(name: &str, label: &str, value: &str, class: &str) -> Markup {
    html! {
        label class={"field " (class)} { span { (label) } input type="text" name=(name) value=(value); }
    }
}

fn area(name: &str, label: &str, value: &str, rows: u8, hint: &str) -> Markup {
    html! {
        label.field style="margin-top:10px" {
            span { (label) }
            textarea name=(name) rows=(rows) placeholder=(hint) spellcheck="false" style="font-family:monospace;width:100%" { (value) }
        }
    }
}

/// One screen of the camera wall.
fn wall_screen(n: u8, s: &WallScreen) -> Markup {
    html! {
        div.fields style="margin-top:10px" {
            (text(&format!("cw_connector{n}"), "Connector (HDMI-A-1; empty = the connected one)", &s.connector, ""))
            (text(&format!("cw_mode{n}"), "Mode (1920x1080@60; empty = automatic)", &s.mode, ""))
        }
        (area(&format!("cw_layout{n}"), "Layout picture (empty = even grid). A name over a square block makes a big tile; . is blank",
            &s.layout, 4, "a a b\na a c\nd e ."))
        (area(&format!("cw_tiles{n}"), "Tiles, one per line: [slot:] camera[, camera] [@seconds] (empty = one per camera)",
            &s.tiles, 5, "a: driveway\ne: garage, street @20"))
    }
}

fn check(name: &str, label: &str, on: bool) -> Markup {
    html! { label.check { input type="checkbox" name=(name) checked[on]; (label) } }
}

/// Renders the editable sections. `template` hides per-device fields.
pub fn render(
    c: &DeviceConfig,
    profiles: &[BoardProfile],
    template: bool,
    numbered: bool,
) -> Markup {
    let step = numbered.then_some("step");
    let has_pw = !c.dmr.master_password.is_empty();
    html! {
        section.card.pad {
            h2 { "What this Pi does" }
            div.fields {
                label.field {
                    span { "Role" }
                    select name="role" {
                        @for r in DeviceRole::ALL {
                            option value=(r.as_str()) selected[c.role == r] { (r.label()) }
                        }
                    }
                }
            }
            p.muted.small style="margin:0" { "Only the settings for the chosen role are shown. The Pi also needs a boot image that has that role's programs." }
            @if !template {
                div.fields {
                    label.field {
                        span { "SD card boot order (Pi 3B+)" }
                        select name="boot_order" {
                            option value="" selected[c.boot_order.is_empty()] { "Site default" }
                            @for o in dmrboot_core::sdcard::BOOT_ORDERS {
                                option value=(o) selected[c.boot_order == o] { (dmrboot_core::sdcard::boot_order_label(o)) }
                            }
                        }
                    }
                    label.field {
                        span { "Local page password (8 characters or more)" }
                        input type="password" name="admin_password" autocomplete="new-password"
                            placeholder=(if c.admin_password.is_empty() { "not set: page is off" } else { "set; leave empty to keep" });
                    }
                }
                (check("admin_page_off", "Turn the local admin page off", false))
                p.muted.small style="margin:0" { "With a password set, http://<the Pi>/admin lets you update the Pi's SD card from the Pi itself. Updating needs the boot server to be reachable. A camera viewer with no password here uses its camera page password." }
                p.muted.small style="margin:0" { "What U-Boot on this Pi's card tries, in order. Network boots the server's image over HTTP; slot 1 is the card's current image, slot 2 the other one. Saved changes are written to the card while the Pi is online." }
            }
            details open data-roles="analog_endpoint" hidden[c.role != DeviceRole::AnalogEndpoint] {
                summary { "Analog repeater endpoint" }
                label.field style="margin-top:10px" {
                    span { "endpoint.toml (ports, links, patches; see the analog-system-endpoint example)" }
                    textarea name="endpoint_toml" rows="18" style="font-family:monospace;width:100%" { (c.analog_endpoint.toml) }
                }
            }
            details open data-roles="meshcore_display" hidden[c.role != DeviceRole::MeshcoreDisplay] {
                summary { "MeshCore message display" }
                div.fields style="margin-top:10px" {
                    (text("mc_url", "RemoteTerm address (https://192.0.2.10:8000)", &c.meshcore.url, ""))
                    (text("mc_fingerprint", "Certificate fingerprint (leave empty: read on save)", &c.meshcore.fingerprint, ""))
                    (text("mc_username", "RemoteTerm user (if it has a login)", &c.meshcore.username, ""))
                    label.field {
                        span { "RemoteTerm password" }
                        input type="password" name="mc_password" autocomplete="new-password"
                            placeholder=(if c.meshcore.password.is_empty() { "not set" } else { "set; leave empty to keep" });
                    }
                    (text("mc_timezone", "Time zone (America/Chicago; empty = server's)", &c.meshcore.timezone, ""))
                }
                label.field style="max-width:320px" {
                    span { "Channel counts on the left cover the last" }
                    select name="mc_activity_minutes" {
                        @for (m, label) in [(15, "15 minutes"), (30, "30 minutes"), (60, "1 hour"), (120, "2 hours"), (240, "4 hours"), (480, "8 hours")] {
                            option value=(m) selected[c.meshcore.activity_minutes == m || (m == 15 && ![30, 60, 120, 240, 480].contains(&c.meshcore.activity_minutes))] { (label) }
                        }
                    }
                }
                label.field style="max-width:320px" {
                    span { "Message text size (smaller fits more messages)" }
                    select name="mc_text_size" {
                        option value="normal" selected[c.meshcore.text_size != "small" && c.meshcore.text_size != "smaller"] { "Normal" }
                        option value="small" selected[c.meshcore.text_size == "small"] { "Small" }
                        option value="smaller" selected[c.meshcore.text_size == "smaller"] { "Smaller" }
                    }
                }
                (check("mc_show_direct", "Show direct messages", c.meshcore.show_direct))
                (check("mc_insecure", "Skip certificate checking (not recommended)", c.meshcore.insecure))
                p.muted.small style="margin:0" { "Needs a MeshCore display boot image. A local certificate is read and trusted when you save; after renewing it, empty the fingerprint and save again. After changing Wi-Fi, build the SD card again." }
            }
            details open data-roles="camera_wall" hidden[c.role != DeviceRole::CameraWall] {
                summary { "Unifi Camera Viewer" }
                @if !template {
                    div.actions style="margin-top:10px;align-items:flex-end" {
                        label.field.s {
                            span { "Tile quality" }
                            select name="unifi_quality" {
                                option value="low" { "Low (many cameras)" }
                                option value="medium" selected { "Medium" }
                                option value="high" { "High" }
                            }
                        }
                        input type="hidden" name="unifi_load" value="";
                        // Not a submit button, so Enter never triggers it.
                        button.btn type="button" onclick="this.form.elements.unifi_load.value='1';this.form.submit()" { "Load cameras from UniFi" }
                    }
                }
                (area("cw_cameras", "Cameras, one per line: name address [fullscreen address]. Optional: leave empty to pick them on the Pi", &c.camwall.cameras, 6,
                    "porch rtsps://192.0.2.10:7441/yourStreamKey?enableSrtp"))
                div.fields style="margin-top:10px" {
                    (text("cw_rotation", "Seconds per camera when a tile rotates", &c.camwall.rotation_interval.to_string(), "s"))
                    (text("cw_spacing", "Gap between tiles (pixels)", &c.camwall.spacing.to_string(), "s"))
                    (text("cw_background", "Background colour", &c.camwall.background, "s"))
                }
                (check("cw_pause", "Disconnect cameras while the TV is off or on another input (HDMI-CEC)", c.camwall.pause_off_screen))
                (wall_screen(1, &c.camwall.screen1))
                details open[!c.camwall.screen2.tiles.is_empty()] {
                    summary { "Second screen (Pi 4 or 5)" }
                    (wall_screen(2, &c.camwall.screen2))
                }
                details open[!c.camwall.custom_yaml.is_empty()] {
                    summary { "Advanced: your own viewpie.yaml" }
                    (area("cw_yaml", "Replaces everything above", &c.camwall.custom_yaml, 12, ""))
                }
                h3 style="margin:14px 0 4px" { "Camera page on the Pi" }
                div.fields {
                    label.field {
                        span { "Password (8 characters or more)" }
                        input type="password" name="cw_page_password" autocomplete="new-password"
                            placeholder=(if c.camwall.page_password.is_empty() { "not set: page is off" } else { "set; leave empty to keep" });
                    }
                }
                (check("cw_page_off", "Turn the camera page off", false))
                p.muted.small { "With a password set, http://<the Pi>/cameras lets you load and pick cameras from the UniFi console on the Pi's own network. The choice is kept on the SD card and replaces the list above, so it works with no boot server." }
                p.muted.small style="margin:0" { "Needs a Unifi Camera Viewer boot image. A Pi 3B+, 4 or 5 is recommended. H.264 is decoded in hardware on a Pi 3 and 4, H.265 on a Pi 4 and 5." }
            }
            div data-roles="meshcore_display camera_wall" hidden[!matches!(c.role, DeviceRole::MeshcoreDisplay | DeviceRole::CameraWall)] {
                div.fields {
                    (text("wifi_ssid", "Wi-Fi name (empty = cable)", &c.network.wifi_ssid, ""))
                    label.field {
                        span { "Wi-Fi password" }
                        input type="password" name="wifi_psk" autocomplete="new-password"
                            placeholder=(if c.network.wifi_psk.is_empty() { "not set" } else { "set; leave empty to keep" });
                    }
                    (text("wifi_country", "Wi-Fi country (US)", &c.network.wifi_country, "s"))
                }
                p.muted.small style="margin:0" { "A Pi learns its Wi-Fi from its SD card, so build the card after setting this." }
            }
            details open data-roles="adsb flightaware" hidden[!c.role.has_map()] {
                summary { "ADS-B receiver (both ADS-B roles)" }
                div.fields style="margin-top:10px" {
                    (text("adsb_lat", "Latitude", &c.adsb.latitude.to_string(), ""))
                    (text("adsb_lon", "Longitude", &c.adsb.longitude.to_string(), ""))
                    (text("adsb_alt", "Antenna height (m)", &c.adsb.altitude_m.to_string(), "s"))
                    (text("adsb_gain", "Gain dB (empty = auto)", &c.adsb.gain, "s"))
                    (text("adsb_ppm", "PPM correction", &c.adsb.ppm.to_string(), "s"))
                    (text("adsb_device", "RTL-SDR index or serial", &c.adsb.device, "s"))
                }
                (check("feed_adsb_lol", "Feed adsb.lol", c.adsb.feed_adsb_lol))
                (check("feed_adsb_fi", "Feed adsb.fi", c.adsb.feed_adsb_fi))
                (check("feed_airplanes_live", "Feed airplanes.live", c.adsb.feed_airplanes_live))
                p.muted.small style="margin:0" { "Aggregator feeds apply to the readsb role. Both roles show a live map on port 8080 of the Pi (link on the device page)." }
            }
            details open data-roles="flightaware" hidden[c.role != DeviceRole::FlightAware] {
                summary { "FlightAware PiAware" }
                div.fields style="margin-top:10px" {
                    (text("fa_feeder_id", "Feeder ID (empty = PiAware gets one, saved here)", &c.flightaware.feeder_id, ""))
                }
                (check("fa_mlat", "MLAT", c.flightaware.mlat))
                (check("fa_mlat_results", "Show MLAT positions on the local map", c.flightaware.mlat_results))
                p.muted.small style="margin:0" { "Needs a FlightAware PiAware boot image (Image type when starting a build). After the first login, claim the feeder at flightaware.com/adsb/piaware/claim from the same public IP, or with the feeder ID." }
            }
        }

        section.card.pad {
            h2 class=[step] { "Network" }
            div.fields {
                @if !template {
                    (text("hostname", "Hostname", &c.hostname, ""))
                    (text("net_address", "Static IP (empty = DHCP)", &c.network.address, ""))
                }
                (text("net_netmask", "Netmask", &c.network.netmask, ""))
                (text("net_gateway", "Gateway", &c.network.gateway, ""))
                (text("net_dns", "DNS (optional)", &c.network.dns, ""))
                (text("net_ntp", "NTP server (optional)", &c.network.ntp, ""))
            }
            @if !template {
                p.muted.small style="margin:0" { "The Pi boots on DHCP first, then switches to this address. Keep it outside the router's DHCP pool." }
            }
        }

        section.card.pad data-roles="mmdvm" hidden[c.role != DeviceRole::Mmdvm] {
            h2 class=[step] { "Modem" }
            div.fields {
                label.field {
                    span { "Connection" }
                    select name="modem_connection" {
                        option value="gpio" selected[c.modem.connection == ModemConnection::Gpio] { "GPIO UART hat" }
                        option value="usb" selected[c.modem.connection == ModemConnection::Usb] { "USB modem" }
                    }
                }
                (text("modem_port", "Serial port (auto or explicit /dev path)", &c.modem.port, ""))
                p.muted { "Auto detects a GPIO hat first when GPIO is selected, then USB serial. USB selection limits detection to USB. Explicit paths bypass probing." }
                label.field {
                    span { "Board profile" }
                    select name="modem_profile" {
                        @for p in profiles {
                            option value=(p.id) selected[p.id == c.modem.profile] { (p.name) }
                        }
                    }
                }
                label.field {
                    span { "UART overlay (Pi 3 / Pi 4)" }
                    select name="modem_overlay" {
                        option value="disable-bt" selected[c.modem.overlay == UartOverlay::DisableBt] { "disable-bt" }
                        option value="miniuart-bt" selected[c.modem.overlay == UartOverlay::MiniuartBt] { "miniuart-bt" }
                        option value="none" selected[c.modem.overlay == UartOverlay::None] { "none" }
                    }
                }
                (text("modem_speed", "UART speed", &c.modem.speed.to_string(), "s"))
            }
            details {
                summary { "Advanced modem settings" }
                div.fields style="margin-top:14px" {
                    (text("tx_delay", "TXDelay", &c.modem.tx_delay.to_string(), "s"))
                    (text("rx_offset", "RXOffset", &c.modem.rx_offset.to_string(), "s"))
                    (text("tx_offset", "TXOffset", &c.modem.tx_offset.to_string(), "s"))
                    (text("dmr_delay", "DMRDelay", &c.modem.dmr_delay.to_string(), "s"))
                    (text("rx_level", "RXLevel", &c.modem.rx_level.to_string(), "s"))
                    (text("tx_level", "TXLevel", &c.modem.tx_level.to_string(), "s"))
                    (text("rf_level", "RFLevel", &c.modem.rf_level.to_string(), "s"))
                    (text("rx_dc_offset", "RXDCOffset", &c.modem.rx_dc_offset.to_string(), "s"))
                    (text("tx_dc_offset", "TXDCOffset", &c.modem.tx_dc_offset.to_string(), "s"))
                }
                div.actions style="margin-top:12px" {
                    (check("tx_invert", "TX invert", c.modem.tx_invert))
                    (check("rx_invert", "RX invert", c.modem.rx_invert))
                    (check("ptt_invert", "PTT invert", c.modem.ptt_invert))
                    (check("use_cos", "Use COS as lockout", c.modem.use_cos_as_lockout))
                    (check("rssi_mapping", "Map RSSI to dBm (RSSIMappingFile)", c.modem.rssi_mapping))
                    (check("modem_trace", "Trace", c.modem.trace))
                    (check("modem_debug", "Debug", c.modem.debug))
                }
                h3 style="margin:18px 0 6px;font-size:14px" { "Per-mode TX level" }
                p.muted.small style="margin:0 0 8px" { "Empty uses TXLevel. DMR, P25, D-STAR and NXDN run on the Pi; the rest are kept for completeness." }
                div.fields {
                    (text("txl_cw_id", "CWIdTXLevel", &opt_str(c.modem.tx_levels.cw_id), "s"))
                    (text("txl_dmr", "DMRTXLevel", &opt_str(c.modem.tx_levels.dmr), "s"))
                    (text("txl_p25", "P25TXLevel", &opt_str(c.modem.tx_levels.p25), "s"))
                    (text("txl_dstar", "D-StarTXLevel", &opt_str(c.modem.tx_levels.dstar), "s"))
                    (text("txl_ysf", "YSFTXLevel", &opt_str(c.modem.tx_levels.ysf), "s"))
                    (text("txl_nxdn", "NXDNTXLevel", &opt_str(c.modem.tx_levels.nxdn), "s"))
                    (text("txl_pocsag", "POCSAGTXLevel", &opt_str(c.modem.tx_levels.pocsag), "s"))
                    (text("txl_fm", "FMTXLevel", &opt_str(c.modem.tx_levels.fm), "s"))
                }
                h3 style="margin:18px 0 6px;font-size:14px" { "Modem protocol" }
                p.muted.small style="margin:0 0 8px" { "Serial (UART) covers GPIO hats and USB modems. I2C and UDP are for other boards; the serial port above is only used with UART." }
                div.fields {
                    label.field {
                        span { "Protocol" }
                        select name="modem_protocol" {
                            option value="uart" selected[c.modem.protocol == ModemProtocol::Uart] { "UART (serial)" }
                            option value="i2c" selected[c.modem.protocol == ModemProtocol::I2c] { "I2C" }
                            option value="udp" selected[c.modem.protocol == ModemProtocol::Udp] { "UDP (network modem)" }
                        }
                    }
                    (text("i2c_port", "I2C port", &c.modem.i2c_port, ""))
                    (text("i2c_address", "I2C address (hex)", &format!("0x{:02X}", c.modem.i2c_address), "s"))
                    (text("udp_modem_address", "UDP modem address", &c.modem.modem_address, ""))
                    (text("udp_modem_port", "UDP modem port", &c.modem.modem_port.to_string(), "s"))
                    (text("udp_local_address", "UDP local address", &c.modem.local_address, ""))
                    (text("udp_local_port", "UDP local port", &c.modem.local_port.to_string(), "s"))
                }
            }
        }

        section.card.pad data-roles="mmdvm" hidden[c.role != DeviceRole::Mmdvm] {
            h2 class=[step] { "Modes" }
            div.box {
                div.head { h2 { "DMR" } (check("dmr_enabled", "Enabled", c.dmr.enabled)) }
                div.fields {
                    (text("dmr_id", "DMR ID", &if c.dmr.id == 0 { String::new() } else { c.dmr.id.to_string() }, "s"))
                    (text("dmr_cc", "Color code", &c.dmr.color_code.to_string(), "s"))
                    (text("dmr_master", "Master address (IP)", &c.dmr.master_address, ""))
                    (text("dmr_port", "Port", &c.dmr.master_port.to_string(), "s"))
                }
                div.fields {
                    label.field.l {
                        span { "Master password (unique to this device)" }
                        input type="password" name="dmr_password" autocomplete="new-password"
                            placeholder=(if has_pw { "set; leave empty to keep" } else { "not set" });
                    }
                    label.check style="align-self:flex-end;min-height:44px" { input type="checkbox" name="dmr_generate"; "Generate a new random password" }
                }
                @if has_pw && !template {
                    details {
                        summary { "Show current master password" }
                        p.mono style="margin:8px 0 0" { (c.dmr.master_password) }
                    }
                }
                div.fields { (text("dmr_options", "Options string (optional)", &c.dmr.options, "l")) }
                div.actions {
                    (check("dmr_slot1", "Slot 1", c.dmr.slot1))
                    (check("dmr_slot2", "Slot 2", c.dmr.slot2))
                    (check("dmr_beacons", "Beacons", c.dmr.beacons))
                    (check("dmr_elc", "Embedded LC only", c.dmr.embedded_lc_only))
                }
            }
            div.box {
                div.head { h2 { "P25" } (check("p25_enabled", "Enabled", c.p25.enabled)) }
                div.fields {
                    (text("p25_nac", "NAC (hex)", &format!("{:03X}", c.p25.nac), "s"))
                    (text("p25_tg", "Talkgroup", &if c.p25.talkgroup == 0 { String::new() } else { c.p25.talkgroup.to_string() }, "s"))
                    (text("p25_address", "Reflector address (IP)", &c.p25.reflector_address, ""))
                    (text("p25_port", "Port", &c.p25.reflector_port.to_string(), "s"))
                }
                (check("p25_self_only", "Self only", c.p25.self_only))
                p.notice.warn { "P25 goes through P25Gateway on the Pi to the master's P25 reflector. Confirm the master's P25 port and talkgroup before relying on it." }
            }
            div.box {
                div.head { h2 { "D-STAR" } (check("dstar_enabled", "Enabled", c.dstar.enabled)) }
                div.fields {
                    (text("dstar_module", "Module (A-Z)", &c.dstar.module, "s"))
                    (text("dstar_reflector", "Reflector at start (like REF001 C, empty = none)", &c.dstar.reflector, ""))
                }
                (check("dstar_self_only", "Self only", c.dstar.self_only))
                (check("dstar_irc", "Use ircDDB (callsign routing)", c.dstar.ircddb_enabled))
                div.fields {
                    (text("dstar_irc_host", "ircDDB host", &c.dstar.ircddb_host, ""))
                    (text("dstar_irc_user", "ircDDB username (empty = callsign)", &c.dstar.ircddb_username, ""))
                    label.field.l {
                        span { "ircDDB password" }
                        input type="password" name="dstar_irc_password" autocomplete="new-password"
                            placeholder=(if c.dstar.ircddb_password.is_empty() { "not set" } else { "set; leave empty to keep" });
                    }
                }
                p.notice.warn { "D-STAR goes through DStarGateway on the Pi to REF, XRF, DCS and XLX reflectors. The modem firmware must support D-STAR. ircDDB needs a registered callsign; without it the gateway still links reflectors." }
            }
            div.box {
                div.head { h2 { "NXDN" } (check("nxdn_enabled", "Enabled", c.nxdn.enabled)) }
                div.fields {
                    (text("nxdn_ran", "RAN (0-63)", &c.nxdn.ran.to_string(), "s"))
                    (text("nxdn_tg", "Talkgroup", &if c.nxdn.talkgroup == 0 { String::new() } else { c.nxdn.talkgroup.to_string() }, "s"))
                    (text("nxdn_address", "Reflector address (IP)", &c.nxdn.reflector_address, ""))
                    (text("nxdn_port", "Port", &c.nxdn.reflector_port.to_string(), "s"))
                }
                (check("nxdn_self_only", "Self only", c.nxdn.self_only))
                p.notice.warn { "NXDN goes through NXDNGateway on the Pi to the master's NXDN reflector. The modem firmware must support NXDN." }
            }
        }

        section.card.pad data-roles="mmdvm" hidden[c.role != DeviceRole::Mmdvm] {
            h2 class=[step] { "Radio and station" }
            div.fields {
                (text("callsign", "Callsign", &c.general.callsign, "s"))
                (text("rx_freq", "RX frequency (MHz)", &hz_to_mhz(c.general.rx_frequency), ""))
                (text("tx_freq", "TX frequency (MHz)", &hz_to_mhz(c.general.tx_frequency), ""))
                (text("power", "Power (W)", &c.general.power.to_string(), "s"))
                label.field {
                    span { "Duplex" }
                    select name="duplex" {
                        option value="1" selected[c.general.duplex] { "Duplex (repeater)" }
                        option value="0" selected[!c.general.duplex] { "Simplex (hotspot)" }
                    }
                }
            }
            div.fields {
                (text("latitude", "Latitude", &format!("{}", c.general.latitude), "s"))
                (text("longitude", "Longitude", &format!("{}", c.general.longitude), "s"))
                (text("height", "Height (m)", &c.general.height.to_string(), "s"))
                (text("location", "Location", &c.general.location, ""))
            }
            div.fields {
                (text("description", "Description", &c.general.description, "l"))
                (text("url", "URL", &c.general.url, "l"))
                (text("timeout", "Timeout (s)", &c.general.timeout.to_string(), "s"))
                (text("mode_hang", "Mode hang (s)", &c.general.mode_hang.to_string(), "s"))
            }
        }

        (screen_section(c, "Screen", step))
    }
}

fn opt_str(v: Option<u32>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

fn screen_section(c: &DeviceConfig, title: &str, step: Option<&str>) -> Markup {
    let d = &c.display;
    let kinds = [
        DisplayKind::None,
        DisplayKind::Nextion,
        DisplayKind::TftSurenoo,
        DisplayKind::Lcdproc,
        DisplayKind::FrameBuffer,
    ];
    html! {
        section.card.pad data-roles="mmdvm" hidden[c.role != DeviceRole::Mmdvm] {
            h2 class=[step] { (title) }
            div.fields {
                label.field {
                    span { "Screen" }
                    select name="display_kind" {
                        @for k in kinds {
                            option value=(k.as_str()) selected[d.kind == k] { (k.label()) }
                        }
                    }
                }
            }
            p.muted.small style="margin:0" { "MMDVM-Display runs next to MMDVM-Host and draws calls on the screen. A serial screen needs a USB serial adapter (such as /dev/ttyUSB0) or a UART the modem is not using, or enter modem for a screen wired to the modem. Character LCDs (HD44780) and OLEDs need extra libraries and are not in the image yet." }
            details open[d.kind == DisplayKind::Nextion] {
                summary { "Nextion" }
                div.fields style="margin-top:14px" {
                    (text("nx_port", "Port", &d.nextion.port, ""))
                    (text("nx_speed", "Speed", &d.nextion.speed.to_string(), "s"))
                    (text("nx_brightness", "Brightness (0-100)", &d.nextion.brightness.to_string(), "s"))
                    (text("nx_idle_brightness", "Idle brightness", &d.nextion.idle_brightness.to_string(), "s"))
                    (text("nx_sleep", "Sleep when idle (s, 0 = never)", &d.nextion.sleep_when_idle.to_string(), "s"))
                    label.field.s {
                        span { "Layout" }
                        select name="nx_layout" {
                            option value="0" selected[d.nextion.screen_layout == 0] { "G4KLX" }
                            option value="2" selected[d.nextion.screen_layout == 2] { "ON7LDS" }
                            option value="3" selected[d.nextion.screen_layout == 3] { "ON7LDS DIY" }
                        }
                    }
                }
                div.actions style="margin-top:12px" {
                    (check("nx_clock", "Show the clock", d.nextion.display_clock))
                    (check("nx_utc", "Clock in UTC", d.nextion.utc))
                }
            }
            details open[d.kind == DisplayKind::TftSurenoo] {
                summary { "Surenoo TFT" }
                div.fields style="margin-top:14px" {
                    (text("tft_port", "Port", &d.tft.port, ""))
                    (text("tft_brightness", "Brightness (0-100)", &d.tft.brightness.to_string(), "s"))
                    (text("tft_layout", "Layout", &d.tft.screen_layout.to_string(), "s"))
                }
            }
            details open[d.kind == DisplayKind::Lcdproc] {
                summary { "LCDproc" }
                div.fields style="margin-top:14px" {
                    (text("lcd_address", "LCDd address", &d.lcdproc.address, ""))
                    (text("lcd_port", "Port", &d.lcdproc.port.to_string(), "s"))
                    (text("lcd_local_port", "Local port (optional)", &d.lcdproc.local_port.map(|p| p.to_string()).unwrap_or_default(), "s"))
                }
                div.actions style="margin-top:12px" {
                    (check("lcd_dim", "Dim on idle", d.lcdproc.dim_on_idle))
                    (check("lcd_clock", "Show the clock", d.lcdproc.display_clock))
                    (check("lcd_utc", "Clock in UTC", d.lcdproc.utc))
                }
            }
            details open[d.kind == DisplayKind::FrameBuffer] {
                summary { "Framebuffer (HDMI, DSI, SPI TFT)" }
                div.fields style="margin-top:14px" {
                    (text("fb_device", "Device", &d.framebuffer.device, ""))
                    (text("fb_brightness", "Brightness (0-100)", &d.framebuffer.brightness.to_string(), "s"))
                    (text("fb_idle_brightness", "Idle brightness", &d.framebuffer.idle_brightness.to_string(), "s"))
                    (text("fb_idle_timeout", "Idle timeout (s, 0 = never)", &d.framebuffer.idle_timeout.to_string(), "s"))
                    label.field.s {
                        span { "Rotation" }
                        select name="fb_rotation" {
                            @for r in [0u32, 90, 180, 270] {
                                option value=(r) selected[d.framebuffer.rotation == r] { (r) "°" }
                            }
                        }
                    }
                }
            }
            details {
                summary { "Date, time and units" }
                div.fields style="margin-top:14px" {
                    (text("disp_date_format", "Date format (strftime, optional)", &d.date_format, ""))
                    (text("disp_time_format", "Time format (strftime, optional)", &d.time_format, ""))
                }
                div.actions style="margin-top:12px" {
                    (check("disp_temp_f", "Temperature in °F", d.temperature_in_f))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frequency_conversion() {
        assert_eq!(mhz_to_hz("439.0125"), Some(439_012_500));
        assert_eq!(mhz_to_hz("444"), Some(444_000_000));
        assert_eq!(mhz_to_hz(""), Some(0));
        assert_eq!(mhz_to_hz("4x4"), None);
        assert_eq!(mhz_to_hz("1.1234567"), None);
        assert_eq!(hz_to_mhz(439_012_500), "439.012500");
    }

    #[test]
    fn old_forms_leave_modem_and_screen_alone() {
        let mut existing = DeviceConfig::default();
        existing.display.kind = DisplayKind::Nextion;
        existing.modem.tx_levels.dmr = Some(40);
        let mut f = FormMap::new();
        f.insert("hostname".into(), "w0pine".into());
        f.insert("rx_freq".into(), "439.0".into());
        f.insert("tx_freq".into(), "444.0".into());
        let (c, errs) = parse(&f, &existing, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(c.display.kind, DisplayKind::Nextion);
        assert_eq!(c.modem.tx_levels.dmr, Some(40));
    }

    #[test]
    fn new_fields_are_read_and_empty_clears_a_level() {
        let mut existing = DeviceConfig::default();
        existing.modem.tx_levels.dmr = Some(40);
        let mut f = FormMap::new();
        f.insert("hostname".into(), "w0pine".into());
        f.insert("rx_freq".into(), "439.0".into());
        f.insert("tx_freq".into(), "444.0".into());
        f.insert("modem_protocol".into(), "udp".into());
        f.insert("txl_dmr".into(), "".into());
        f.insert("txl_ysf".into(), "55".into());
        f.insert("display_kind".into(), "nextion".into());
        let (c, errs) = parse(&f, &existing, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(c.modem.protocol, ModemProtocol::Udp);
        assert_eq!(c.modem.tx_levels.dmr, None);
        assert_eq!(c.modem.tx_levels.ysf, Some(55));
        assert_eq!(c.display.kind, DisplayKind::Nextion);
    }

    #[test]
    fn role_settings_are_read() {
        let mut f = FormMap::new();
        f.insert("hostname".into(), "adsb1".into());
        f.insert("rx_freq".into(), "".into());
        f.insert("tx_freq".into(), "".into());
        f.insert("role".into(), "adsb".into());
        f.insert("adsb_lat".into(), "35.5".into());
        f.insert("adsb_lon".into(), "-78.25".into());
        f.insert("feed_adsb_lol".into(), "on".into());
        f.insert("endpoint_toml".into(), "a = 1\r\nb = 2".into());
        let (c, errs) = parse(&f, &DeviceConfig::default(), false);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(c.role, DeviceRole::Adsb);
        assert_eq!(c.adsb.latitude, 35.5);
        assert!(c.adsb.feed_adsb_lol && !c.adsb.feed_adsb_fi);
        assert_eq!(c.analog_endpoint.toml, "a = 1\nb = 2");
        assert!(!c.flightaware.mlat);
        // An old form without a role leaves the role alone.
        let mut g = FormMap::new();
        g.insert("hostname".into(), "adsb1".into());
        let (d, _) = parse(&g, &c, false);
        assert_eq!(d.role, DeviceRole::Adsb);
    }

    #[test]
    fn parse_keeps_password_when_empty() {
        let mut existing = DeviceConfig::default();
        existing.dmr.master_password = "old".into();
        let mut f = FormMap::new();
        f.insert("hostname".into(), "W0PINE-Summit".into());
        f.insert("dmr_enabled".into(), "on".into());
        f.insert("dmr_password".into(), "".into());
        f.insert("rx_freq".into(), "439.0".into());
        f.insert("tx_freq".into(), "444.0".into());
        f.insert("p25_nac".into(), "f7e".into());
        let (c, errs) = parse(&f, &existing, false);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(c.hostname, "w0pine-summit");
        assert_eq!(c.dmr.master_password, "old");
        assert!(c.dmr.enabled);
        assert!(!c.p25.enabled);
        assert_eq!(c.p25.nac, 0xF7E);
        assert_eq!(c.general.rx_frequency, 439_000_000);
    }

    #[test]
    fn parse_reports_bad_numbers() {
        let mut f = FormMap::new();
        f.insert("dmr_id".into(), "abc".into());
        let (_, errs) = parse(&f, &DeviceConfig::default(), false);
        assert_eq!(errs.len(), 1);
    }
}
