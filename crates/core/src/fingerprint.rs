//! Serial number handling and the short fingerprint code shown on the Pi and
//! in the admin UI so an admin can match a pending entry to physical hardware.
//!
//! The fingerprint is NOT a secret. It only helps a human tell devices apart.

use sha2::{Digest, Sha256};

/// Crockford-style alphabet without I, L, O, U to avoid misreading.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Normalize a Raspberry Pi serial number to the 8 lowercase hex characters the
/// network bootloader uses as its TFTP directory prefix.
///
/// Accepts the 16-character form from `/proc/cpuinfo`, the 8-character form,
/// with or without a `0x` prefix. Returns `None` for anything that is not hex.
pub fn normalize_serial(raw: &str) -> Option<String> {
    let s = raw.trim().trim_start_matches("0x").trim_start_matches("0X");
    let s = s.trim_matches(char::from(0));
    if s.is_empty() || s.len() > 16 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let tail = if lower.len() > 8 {
        &lower[lower.len() - 8..]
    } else {
        &lower
    };
    Some(format!("{tail:0>8}"))
}

/// Six-character fingerprint shown as `XXX-XXX`, derived from the normalized serial.
pub fn fingerprint(serial: &str) -> String {
    let serial = normalize_serial(serial).unwrap_or_else(|| serial.to_ascii_lowercase());
    let digest = Sha256::digest(format!("dmrboot-fp:{serial}").as_bytes());
    let mut out = String::with_capacity(7);
    for (i, b) in digest.iter().take(6).enumerate() {
        if i == 3 {
            out.push('-');
        }
        out.push(ALPHABET[(*b as usize) % 32] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_long_serial() {
        assert_eq!(
            normalize_serial("100000009F3A21C7").as_deref(),
            Some("9f3a21c7")
        );
        assert_eq!(normalize_serial("0x9f3a21c7").as_deref(), Some("9f3a21c7"));
        assert_eq!(normalize_serial("abc").as_deref(), Some("00000abc"));
        assert_eq!(normalize_serial("../etc"), None);
        assert_eq!(normalize_serial(""), None);
    }

    #[test]
    fn fingerprint_is_stable_and_formatted() {
        let a = fingerprint("100000009f3a21c7");
        let b = fingerprint("9F3A21C7");
        assert_eq!(a, b);
        assert_eq!(a.len(), 7);
        assert_eq!(&a[3..4], "-");
        assert_ne!(a, fingerprint("0c71d4e2"));
    }
}
