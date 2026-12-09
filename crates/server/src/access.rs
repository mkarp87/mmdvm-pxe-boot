//! SSH and console login for the Pis: a site-wide login that each device can
//! override or switch off, plus a per-device Dropbear host key kept here so it
//! survives reboots of the RAM-only OS.

use anyhow::{bail, Result};
use base64::Engine;
use dmrboot_core::wire::SshLogin;
use rand::RngExt;
use rusqlite::{params, OptionalExtension};
use sha_crypt::{CustomizedPasswordHasher, Params, ShaCrypt};

use crate::db::Db;

/// Names the agent must never take over on the Pi.
const RESERVED: &[&str] = &[
    "root",
    "daemon",
    "bin",
    "sys",
    "sync",
    "mail",
    "proxy",
    "www-data",
    "backup",
    "operator",
    "haldaemon",
    "dbus",
    "ftp",
    "nobody",
    "sshd",
    "mosquitto",
    "default",
    "admin-agent",
];

pub fn valid_user(u: &str) -> bool {
    let mut chars = u.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase() || c == '_')
        && u.len() <= 32
        && u.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && !RESERVED.contains(&u)
}

/// SHA-512 crypt, which the Pi's glibc `crypt()` checks for console and SSH logins.
pub fn hash_password(pw: &str) -> Result<String> {
    if pw.len() < 8 {
        bail!("the password must be at least 8 characters");
    }
    if pw.contains(['\n', '\r', '\0']) {
        bail!("the password can't contain line breaks");
    }
    let mut salt = [0u8; 12];
    rand::rng().fill(&mut salt);
    let h = ShaCrypt::default()
        .hash_password_customized(pw.as_bytes(), &salt, None, None, Params::new(100_000)?)
        .map_err(|e| anyhow::anyhow!("hashing: {e}"))?;
    Ok(h.to_string())
}

/// Accepts OpenSSH public key lines; returns them cleaned, or the first bad line.
pub fn parse_keys(text: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut parts = line.split_whitespace();
        let kind = parts.next().unwrap_or("");
        let blob = parts.next().unwrap_or("");
        let ok_kind = matches!(
            kind,
            "ssh-ed25519"
                | "ssh-rsa"
                | "ecdsa-sha2-nistp256"
                | "ecdsa-sha2-nistp384"
                | "ecdsa-sha2-nistp521"
                | "sk-ssh-ed25519@openssh.com"
                | "sk-ecdsa-sha2-nistp256@openssh.com"
        );
        if !ok_kind
            || base64::engine::general_purpose::STANDARD
                .decode(blob)
                .is_err()
        {
            let short: String = line.chars().take(40).collect();
            bail!("not an SSH public key: {short}");
        }
        out.push(line.to_string());
    }
    Ok(out)
}

/// A new ed25519 host key in Dropbear's own file format, base64.
pub fn new_host_key() -> String {
    let mut seed = [0u8; 32];
    rand::rng().fill(&mut seed);
    let pubkey = ed25519_dalek::SigningKey::from_bytes(&seed)
        .verifying_key()
        .to_bytes();
    let mut file = Vec::with_capacity(83);
    put_string(&mut file, b"ssh-ed25519");
    let mut both = seed.to_vec();
    both.extend_from_slice(&pubkey);
    put_string(&mut file, &both);
    base64::engine::general_purpose::STANDARD.encode(file)
}

/// The OpenSSH public line for a host key made by [`new_host_key`].
pub fn host_public_line(host_key_b64: &str) -> Option<String> {
    let file = base64::engine::general_purpose::STANDARD
        .decode(host_key_b64)
        .ok()?;
    if file.len() != 83 {
        return None;
    }
    let pubkey = &file[19 + 32..];
    let mut blob = Vec::new();
    put_string(&mut blob, b"ssh-ed25519");
    put_string(&mut blob, pubkey);
    Some(format!(
        "ssh-ed25519 {}",
        base64::engine::general_purpose::STANDARD.encode(blob)
    ))
}

/// SHA256 fingerprint as `ssh-keygen -l` prints it.
pub fn host_fingerprint(host_key_b64: &str) -> Option<String> {
    use sha2::Digest;
    let line = host_public_line(host_key_b64)?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(line.split_whitespace().nth(1)?)
        .ok()?;
    let d = sha2::Sha256::digest(blob);
    Some(format!(
        "SHA256:{}",
        base64::engine::general_purpose::STANDARD_NO_PAD.encode(d)
    ))
}

fn put_string(out: &mut Vec<u8>, s: &[u8]) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s);
}

/// The site-wide login.
#[derive(Debug, Clone, Default)]
pub struct SiteLogin {
    pub enabled: bool,
    pub user: String,
    pub password_hash: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceMode {
    Site,
    Custom,
    Off,
}

impl DeviceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceMode::Site => "site",
            DeviceMode::Custom => "custom",
            DeviceMode::Off => "off",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "custom" => DeviceMode::Custom,
            "off" => DeviceMode::Off,
            _ => DeviceMode::Site,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DeviceLogin {
    pub mode: DeviceMode,
    pub user: String,
    pub password_hash: String,
    pub keys: Vec<String>,
    pub host_key: String,
}

impl Db {
    pub fn site_login(&self) -> SiteLogin {
        SiteLogin {
            enabled: self.setting_bool("ssh_enabled", false),
            user: self.setting_or("ssh_user", "pi-admin"),
            password_hash: self.setting_or("ssh_password_hash", ""),
            keys: self
                .setting_or("ssh_keys", "")
                .lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect(),
        }
    }

    pub fn save_site_login(&self, s: &SiteLogin) -> Result<()> {
        self.set_setting("ssh_enabled", if s.enabled { "1" } else { "0" })?;
        self.set_setting("ssh_user", &s.user)?;
        self.set_setting("ssh_password_hash", &s.password_hash)?;
        self.set_setting("ssh_keys", &s.keys.join("\n"))?;
        Ok(())
    }

    /// The device's login settings; makes its host key on first use.
    pub fn device_login(&self, device_id: i64) -> Result<DeviceLogin> {
        let row = self.with_conn(|c| {
            c.query_row(
                "SELECT mode, user, pw_hash, keys, host_key FROM device_access WHERE device_id=?1",
                [device_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
        })?;
        match row {
            Some((mode, user, pw, keys, host_key)) => Ok(DeviceLogin {
                mode: DeviceMode::parse(&mode),
                user,
                password_hash: pw,
                keys: keys
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect(),
                host_key,
            }),
            None => {
                let d = DeviceLogin {
                    mode: DeviceMode::Site,
                    user: String::new(),
                    password_hash: String::new(),
                    keys: Vec::new(),
                    host_key: new_host_key(),
                };
                self.save_device_login(device_id, &d)?;
                Ok(d)
            }
        }
    }

    pub fn save_device_login(&self, device_id: i64, d: &DeviceLogin) -> Result<()> {
        self.with_conn(|c| {
            c.execute(
                "INSERT INTO device_access(device_id, mode, user, pw_hash, keys, host_key)
                 VALUES(?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(device_id) DO UPDATE SET mode=excluded.mode, user=excluded.user,
                   pw_hash=excluded.pw_hash, keys=excluded.keys, host_key=excluded.host_key",
                params![
                    device_id,
                    d.mode.as_str(),
                    d.user,
                    d.password_hash,
                    d.keys.join("\n"),
                    d.host_key
                ],
            )
        })?;
        Ok(())
    }

    /// What the agent should set up on this device right now, if anything.
    pub fn effective_login(&self, device_id: i64) -> Result<Option<SshLogin>> {
        let d = self.device_login(device_id)?;
        let (user, password_hash, keys) = match d.mode {
            DeviceMode::Off => return Ok(None),
            DeviceMode::Custom => (d.user, d.password_hash, d.keys),
            DeviceMode::Site => {
                let s = self.site_login();
                if !s.enabled {
                    return Ok(None);
                }
                (s.user, s.password_hash, s.keys)
            }
        };
        if user.is_empty() || (password_hash.is_empty() && keys.is_empty()) {
            return Ok(None);
        }
        Ok(Some(SshLogin {
            user,
            password_hash,
            authorized_keys: keys,
            host_key: d.host_key,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_matches_dropbear_layout() {
        let k = new_host_key();
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&k)
            .unwrap();
        assert_eq!(raw.len(), 83);
        assert_eq!(&raw[..15], b"\0\0\0\x0bssh-ed25519");
        assert_eq!(&raw[15..19], &[0, 0, 0, 64]);
        let line = host_public_line(&k).unwrap();
        assert!(line.starts_with("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI"));
        assert!(host_fingerprint(&k).unwrap().starts_with("SHA256:"));
    }

    #[test]
    fn password_hash_is_sha512_crypt() {
        let h = hash_password("correct horse").unwrap();
        assert!(h.starts_with("$6$rounds=100000$"), "{h}");
        assert!(hash_password("short").is_err());
    }

    #[test]
    fn users_and_keys() {
        assert!(valid_user("pi-admin"));
        assert!(!valid_user("root"));
        assert!(!valid_user("Bad"));
        assert!(!valid_user("9lives"));
        assert!(parse_keys("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIYtutaf0dc1xe9shuFORFwV57KpepdzCa/bQMIcXwRb me@laptop\n\n# note").unwrap().len() == 1);
        assert!(parse_keys("hello world").is_err());
    }

    #[test]
    fn effective_login_follows_site_and_override() {
        let db = Db::memory();
        let id = db
            .insert_pending(
                "1234abcd",
                "dc:a6:32:00:00:01",
                "pi4",
                "X",
                "192.0.2.5",
                &Default::default(),
            )
            .unwrap();
        assert!(db.effective_login(id).unwrap().is_none());
        db.save_site_login(&SiteLogin {
            enabled: true,
            user: "pi-admin".into(),
            password_hash: "$6$x$y".into(),
            keys: vec![],
        })
        .unwrap();
        let l = db.effective_login(id).unwrap().unwrap();
        assert_eq!(l.user, "pi-admin");
        let key = l.host_key.clone();
        let mut d = db.device_login(id).unwrap();
        d.mode = DeviceMode::Off;
        db.save_device_login(id, &d).unwrap();
        assert!(db.effective_login(id).unwrap().is_none());
        d.mode = DeviceMode::Custom;
        d.user = "fieldtech".into();
        d.keys = vec!["ssh-ed25519 AAAA".into()];
        db.save_device_login(id, &d).unwrap();
        let l = db.effective_login(id).unwrap().unwrap();
        assert_eq!(l.user, "fieldtech");
        assert_eq!(l.host_key, key, "host key stays the same");
    }
}
