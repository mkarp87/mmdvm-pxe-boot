//! Settings of the non-MMDVM roles turned into program arguments and files.

use crate::model::{AdsbConfig, FlightAwareConfig};

pub const ENDPOINT_TOML: &str = "/run/dmrboot/endpoint.toml";
pub const READSB_DIR: &str = "/run/dmrboot/readsb";
pub const DUMP1090_DIR: &str = "/run/dmrboot/dump1090-fa";
/// The map pages link `data/` to the JSON directories above.
pub const TAR1090_HTML: &str = "/usr/share/tar1090";
pub const SKYAWARE_HTML: &str = "/usr/share/skyaware";
/// Port of the aircraft map (the same as a stock PiAware's SkyAware).
pub const MAP_PORT: u16 = 8080;
pub const PIAWARE_CONF: &str = "/etc/piaware.conf";
pub const PIAWARE_CACHE: &str = "/var/cache/piaware";
pub const HTTPD_CONF: &str = "/etc/dmrboot-httpd.conf";

/// Arguments for busybox httpd serving one map directory.
pub fn httpd_args(html: &str) -> Vec<String> {
    vec![
        "httpd".into(),
        "-f".into(),
        "-p".into(),
        MAP_PORT.to_string(),
        "-h".into(),
        html.into(),
        "-c".into(),
        HTTPD_CONF.into(),
    ]
}

/// Arguments for dump1090-fa (FlightAware role).
pub fn dump1090_args(a: &AdsbConfig) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "--device-type".into(),
        "rtlsdr".into(),
        "--device".into(),
        a.device.trim().to_string(),
        "--lat".into(),
        format!("{:.5}", a.latitude),
        "--lon".into(),
        format!("{:.5}", a.longitude),
        "--max-range".into(),
        "360".into(),
        "--fix".into(),
        "--net".into(),
        "--net-bi-port".into(),
        "30004,30104".into(),
        "--net-bo-port".into(),
        "30005".into(),
        "--net-sbs-port".into(),
        "30003".into(),
        "--json-location-accuracy".into(),
        "1".into(),
        "--write-json".into(),
        DUMP1090_DIR.into(),
        "--quiet".into(),
    ];
    let gain = a.gain.trim();
    if gain.parse::<f64>().is_ok() {
        v.push("--gain".into());
        v.push(gain.to_string());
    } else {
        v.push("--adaptive-range".into());
    }
    if a.ppm != 0 {
        v.push("--ppm".into());
        v.push(a.ppm.to_string());
    }
    v
}

/// `/etc/piaware.conf`: PiAware only uploads; dump1090-fa is run by the agent.
pub fn piaware_conf(f: &FlightAwareConfig) -> String {
    let yn = |b: bool| if b { "yes" } else { "no" };
    let mut s = String::from(
        "# Written by dmrboot at every start; edit the device page instead.\n\
         receiver-type other\n\
         receiver-host 127.0.0.1\n\
         receiver-port 30005\n\
         allow-auto-updates no\n\
         allow-manual-updates no\n\
         use-gpsd no\n",
    );
    s.push_str(&format!("allow-mlat {}\n", yn(f.mlat)));
    s.push_str(&format!("mlat-results {}\n", yn(f.mlat_results)));
    let id = f.feeder_id.trim();
    if is_uuid(id) {
        s.push_str(&format!("feeder-id {id}\n"));
    }
    s
}

/// A FlightAware feeder ID: 8-4-4-4-12 hex digits.
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(p, n)| p.len() == n && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Blanks every `secret = "..."` value, so a copy without secrets (SD cards
/// built without the password) does not carry the master link secret.
pub fn redact_secrets(toml: &str) -> String {
    toml.lines()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with("secret") && t[6..].trim_start().starts_with('=') {
                let indent = &l[..l.len() - t.len()];
                format!("{indent}secret = \"\"")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Arguments for `readsb`, from the receiver settings.
pub fn readsb_args(a: &AdsbConfig) -> Vec<String> {
    let mut v: Vec<String> = vec![
        "--device-type".into(),
        "rtlsdr".into(),
        "--device".into(),
        a.device.trim().to_string(),
        "--lat".into(),
        format!("{:.5}", a.latitude),
        "--lon".into(),
        format!("{:.5}", a.longitude),
        "--net".into(),
        "--net-bo-port".into(),
        "30005".into(),
        "--net-sbs-port".into(),
        "30003".into(),
        "--write-json".into(),
        READSB_DIR.into(),
        "--quiet".into(),
    ];
    let gain = a.gain.trim();
    if gain.parse::<f64>().is_ok() {
        v.push("--gain".into());
        v.push(gain.to_string());
    }
    if a.ppm != 0 {
        v.push("--ppm".into());
        v.push(a.ppm.to_string());
    }
    for (on, host) in [
        (a.feed_adsb_lol, "in.adsb.lol"),
        (a.feed_adsb_fi, "feed.adsb.fi"),
        (a.feed_airplanes_live, "feed.airplanes.live"),
    ] {
        if on {
            v.push("--net-connector".into());
            v.push(format!("{host},30004,beast_reduce_plus_out"));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_blanked() {
        let t = "[[links]]\nname = \"dmr\"\n  secret = \"abc\"\nsecretive = 1\nnode_id = \"x\"\n";
        let r = redact_secrets(t);
        assert!(r.contains("  secret = \"\""));
        assert!(!r.contains("abc"));
        assert!(r.contains("node_id = \"x\""));
    }

    #[test]
    fn piaware_settings() {
        let mut f = FlightAwareConfig::default();
        let c = piaware_conf(&f);
        assert!(c.contains("receiver-type other\n"));
        assert!(c.contains("allow-mlat yes"));
        assert!(!c.contains("feeder-id"));
        f.feeder_id = "0123abcd-0000-4000-8000-0123456789ab".into();
        f.mlat = false;
        let c = piaware_conf(&f);
        assert!(c.contains("feeder-id 0123abcd-0000-4000-8000-0123456789ab\n"));
        assert!(c.contains("allow-mlat no"));
        assert!(!is_uuid("not-a-uuid"));
        let d = dump1090_args(&AdsbConfig::default()).join(" ");
        assert!(d.contains("--write-json /run/dmrboot/dump1090-fa"));
        assert!(d.contains("--adaptive-range"));
    }

    #[test]
    fn readsb_arguments() {
        let a = AdsbConfig {
            latitude: 35.0,
            longitude: -78.5,
            gain: "40.2".into(),
            ppm: 3,
            feed_adsb_lol: true,
            ..Default::default()
        };
        let v = readsb_args(&a).join(" ");
        assert!(v.contains("--lat 35.00000 --lon -78.50000"));
        assert!(v.contains("--gain 40.2"));
        assert!(v.contains("--ppm 3"));
        assert!(v.contains("--net-connector in.adsb.lol,30004,beast_reduce_plus_out"));
        assert!(!v.contains("feed.adsb.fi"));
        let auto = readsb_args(&AdsbConfig::default()).join(" ");
        assert!(!auto.contains("--gain"));
    }
}
