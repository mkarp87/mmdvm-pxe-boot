//! `meshcore.conf`, the plain settings file on a MeshCore display's SD card.
//!
//! One `KEY=value` per line. The display program fills in whatever the admin
//! UI left blank from it, and the network script reads the Wi-Fi lines.

use crate::model::{DeviceConfig, MeshcoreConfig};

pub const CARD_FILE: &str = "meshcore.conf";

/// 64 hex digits, with or without colons or openssl's `... Fingerprint=` prefix.
pub fn parse_fingerprint(s: &str) -> Option<[u8; 32]> {
    let s = s.rsplit('=').next()?;
    let hex: String = s
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .collect();
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// The value of `key`, if the file has a non-empty one. Surrounding space is
/// dropped, except inside a Wi-Fi password.
pub fn value<'a>(file: &'a str, key: &str) -> Option<&'a str> {
    file.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| {
            let v = v.trim_end_matches('\r');
            if key == "WIFI_PSK" {
                v
            } else {
                v.trim()
            }
        })
        .filter(|v| !v.is_empty())
}

/// Fills the blank settings of `config` from the card file. Settings made in
/// the admin UI win.
pub fn fill_from_card(config: &mut MeshcoreConfig, file: &str) {
    let fill = |target: &mut String, key: &str| {
        if target.trim().is_empty() {
            if let Some(v) = value(file, key) {
                *target = v.to_string();
            }
        }
    };
    fill(&mut config.url, "REMOTETERM_URL");
    fill(&mut config.fingerprint, "REMOTETERM_FINGERPRINT");
    fill(&mut config.username, "REMOTETERM_USERNAME");
    fill(&mut config.password, "REMOTETERM_PASSWORD");
    fill(&mut config.timezone, "TIMEZONE");
}

/// The file written onto a new card. `include_password` covers the RemoteTerm
/// password only; the Wi-Fi password is always needed to get online.
pub fn card_file(config: Option<&DeviceConfig>, include_password: bool) -> String {
    let default = DeviceConfig::default();
    let c = config.unwrap_or(&default);
    let m = &c.meshcore;
    let one = |s: &str| s.replace(['\r', '\n'], "");
    let password = if include_password {
        one(&m.password)
    } else {
        String::new()
    };
    format!(
        "# MeshCore display settings. Edit on any computer, then boot the Pi.\n\
         # Settings saved in the boot server's admin page win over these.\n\
         REMOTETERM_URL={}\n\
         REMOTETERM_FINGERPRINT={}\n\
         REMOTETERM_USERNAME={}\n\
         REMOTETERM_PASSWORD={password}\n\
         TIMEZONE={}\n\
         # Leave WIFI_SSID empty on a Pi with a network cable.\n\
         WIFI_SSID={}\n\
         WIFI_PSK={}\n\
         WIFI_COUNTRY={}\n",
        one(&m.url),
        one(&m.fingerprint),
        one(&m.username),
        one(&m.timezone),
        one(&c.network.wifi_ssid),
        one(&c.network.wifi_psk),
        if c.network.wifi_country.is_empty() {
            "US".to_string()
        } else {
            one(&c.network.wifi_country)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints() {
        let plain = "ab".repeat(32);
        let colons = vec!["AB"; 32].join(":");
        let openssl = format!("sha256 Fingerprint={colons}");
        for s in [plain, colons, openssl] {
            assert_eq!(parse_fingerprint(&s), Some([0xab; 32]));
        }
        assert_eq!(parse_fingerprint("abcd"), None);
        assert_eq!(parse_fingerprint(&"é".repeat(32)), None);
    }

    #[test]
    fn card_file_round_trip_and_precedence() {
        let mut c = DeviceConfig::default();
        c.meshcore.url = "https://192.0.2.10:8000".into();
        c.meshcore.password = "s3cret".into();
        c.network.wifi_ssid = "field net".into();
        c.network.wifi_psk = " pass=word ".into();
        let file = card_file(Some(&c), false);
        assert!(!file.contains("s3cret"));
        assert_eq!(value(&file, "WIFI_PSK"), Some(" pass=word "));
        assert_eq!(value(&file, "WIFI_SSID"), Some("field net"));
        assert_eq!(value(&file, "REMOTETERM_USERNAME"), None);

        let mut blank = MeshcoreConfig::default();
        fill_from_card(&mut blank, &file);
        assert_eq!(blank.url, "https://192.0.2.10:8000");
        let mut set = MeshcoreConfig {
            url: "http://198.51.100.1:8000".into(),
            ..Default::default()
        };
        fill_from_card(&mut set, &file);
        assert_eq!(set.url, "http://198.51.100.1:8000");
    }
}
