//! EEPROM bootloader settings shared by the server and the read-only agent.
//! These are not Raspberry Pi config.txt settings.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EepromProfile {
    pub boot_order: u32,
    pub tftp_file_timeout: u32,
    pub net_boot_max_retries: i32,
}

impl Default for EepromProfile {
    fn default() -> Self {
        Self {
            boot_order: 0xf21,
            tftp_file_timeout: 120_000,
            net_boot_max_retries: 2,
        }
    }
}

impl EepromProfile {
    /// Deliberately restrict the recovery GUI to bounded, known boot orders.
    pub fn valid(self) -> bool {
        matches!(self.boot_order, 0xf21 | 0xf12 | 0xf241)
            && (5_000..=600_000).contains(&self.tftp_file_timeout)
            && (0..=10).contains(&self.net_boot_max_retries)
    }
}

/// None means the configuration could not be read or an option is ambiguous.
/// We report only the three relevant settings, never the full EEPROM config
/// (it may contain credentials for HTTP boot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EepromStatus {
    pub build_timestamp: Option<u64>,
    pub config_source: String,
    pub boot_id: String,
    pub boot_order: Option<u32>,
    pub tftp_file_timeout: Option<u32>,
    pub net_boot_max_retries: Option<i32>,
}

pub fn parse_boot_order(value: &str) -> Option<u32> {
    let value = value.trim();
    let digits = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))?;
    u32::from_str_radix(digits, 16).ok().filter(|v| *v != 0)
}

/// EEPROM executes the nibbles from right to left. Stop and repeat terminate
/// the sequence; a 2 to their left does not mean network boot is reachable.
pub fn has_network_boot(mut order: u32) -> bool {
    for _ in 0..8 {
        match order & 0xf {
            2 => return true,
            0xe | 0xf => return false,
            _ => order >>= 4,
        }
        if order == 0 {
            break;
        }
    }
    false
}

/// Only interpret unconditional settings. If a relevant option is set in any
/// other filter block, do not guess which conditional value the ROM used.
fn setting<'a>(config: &'a str, key: &str) -> (Option<&'a str>, bool) {
    let mut unconditional = true;
    let mut value = None;
    let mut ambiguous = false;
    for line in config.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.starts_with('[') {
            unconditional = line.eq_ignore_ascii_case("[all]");
        } else if let Some((name, v)) = line.split_once('=') {
            if !name.trim().eq_ignore_ascii_case(key) {
                continue;
            }
            if unconditional {
                value = Some(v.trim());
            } else {
                ambiguous = true;
            }
        }
    }
    (value.filter(|_| !ambiguous), ambiguous)
}

impl EepromStatus {
    pub fn read_config(&mut self, config: &str) {
        let (order, _) = setting(config, "BOOT_ORDER");
        self.boot_order = order.and_then(parse_boot_order);
        let (timeout, ambiguous) = setting(config, "TFTP_FILE_TIMEOUT");
        self.tftp_file_timeout = match (timeout, ambiguous) {
            (Some(v), false) => v.parse().ok(),
            (None, false) => Some(30_000),
            _ => None,
        };
        let (retries, ambiguous) = setting(config, "NET_BOOT_MAX_RETRIES");
        self.net_boot_max_retries = match (retries, ambiguous) {
            (Some(v), false) => v.parse().ok(),
            (None, false) => Some(0),
            _ => None,
        };
    }

    pub fn observed_profile(&self) -> Option<EepromProfile> {
        Some(EepromProfile {
            boot_order: self.boot_order?,
            tftp_file_timeout: self.tftp_file_timeout?,
            net_boot_max_retries: self.net_boot_max_retries?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_order_is_read_right_to_left() {
        assert!(has_network_boot(0xf21));
        assert!(has_network_boot(0xf12));
        assert!(!has_network_boot(0xf41));
        assert!(!has_network_boot(0x2f1));
        assert!(!has_network_boot(0x2e1));
        assert_eq!(parse_boot_order(" 0XF21 "), Some(0xf21));
        assert_eq!(parse_boot_order("invalid"), None);
    }

    #[test]
    fn readback_defaults_and_explicit_values() {
        let mut status = EepromStatus::default();
        assert_eq!(status.observed_profile(), None);
        status.read_config("[all]\nBOOT_ORDER=0xf21\n");
        assert_eq!(status.tftp_file_timeout, Some(30_000));
        assert_eq!(status.net_boot_max_retries, Some(0));
        status.read_config(
            "BOOT_ORDER=0xf21\nTFTP_FILE_TIMEOUT=120000 # WAN\nNET_BOOT_MAX_RETRIES=2\n",
        );
        assert_eq!(status.observed_profile(), Some(EepromProfile::default()));
    }

    #[test]
    fn conditional_or_malformed_values_are_unknown() {
        let mut status = EepromStatus::default();
        status.read_config("BOOT_ORDER=0xf21\n[pi4]\nBOOT_ORDER=0xf41\nTFTP_FILE_TIMEOUT=x\n");
        assert_eq!(status.boot_order, None);
        assert_eq!(status.tftp_file_timeout, None);
        assert_eq!(status.observed_profile(), None);
    }

    #[test]
    fn reject_unbounded_profiles() {
        assert!(!EepromProfile {
            net_boot_max_retries: -1,
            ..EepromProfile::default()
        }
        .valid());
        assert!(!EepromProfile {
            boot_order: 0xf41,
            ..EepromProfile::default()
        }
        .valid());
        assert!(EepromProfile::default().valid());
    }
}
