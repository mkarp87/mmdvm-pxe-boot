//! Keeping the clock right on a Pi with no RTC: step it from the boot
//! server's time on first contact if it is clearly unset, and run BusyBox
//! ntpd against the device's NTP servers (or the site list).

use dmrboot_core::wire::TimeInfo;

use crate::state::Shared;
use crate::sys::{may_change_system, now, run};

/// 2026-01-01: anything earlier means the clock was never set this boot.
const CLOCK_FLOOR: u64 = 1_767_225_600;
const NTP_STATE: &str = "/run/dmrboot/ntp.state";
const NTP_HOOK: &str = "/usr/libexec/dmrboot-ntp-hook";

/// The default gateway from the kernel's routing table.
pub fn default_gateway() -> Option<String> {
    let text = std::fs::read_to_string("/proc/net/route").ok()?;
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() > 2 && f[1] == "00000000" {
            let v = u32::from_str_radix(f[2], 16).ok()?;
            let b = v.to_le_bytes();
            return Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]));
        }
    }
    None
}

/// The servers to use: the device's own field, else the site list.
pub fn servers(device_ntp: &str, site: &[String], gateway: Option<&str>) -> Vec<String> {
    let list: Vec<String> = if device_ntp.trim().is_empty() {
        site.to_vec()
    } else {
        device_ntp
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    };
    let mut out = Vec::new();
    for s in list {
        let s = if s == "gateway" {
            match gateway {
                Some(g) => g.to_string(),
                None => continue,
            }
        } else {
            s
        };
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn ntp_synced() -> bool {
    std::fs::read_to_string(NTP_STATE)
        .map(|s| {
            matches!(
                s.split_whitespace().next(),
                Some("step" | "stratum" | "periodic")
            )
        })
        .unwrap_or(false)
}

#[derive(Default)]
pub struct Clock {
    running: Vec<String>,
}

impl Clock {
    /// Called with every server reply.
    pub fn update(&mut self, shared: &Shared, t: &TimeInfo) {
        if !may_change_system() {
            return;
        }
        if now() < CLOCK_FLOOR && t.server_time >= CLOCK_FLOOR {
            match run("date", &["-u", "-s", &format!("@{}", t.server_time)]) {
                Ok(_) => {
                    shared.lock().time_source = "boot server".into();
                    shared.agent_log("clock set from the boot server");
                }
                Err(e) => shared.agent_log(format!("setting the clock: {e}")),
            }
        }
        let device_ntp = {
            let mut g = shared.lock();
            g.ntp_site = t.ntp.clone();
            g.config
                .as_ref()
                .map(|c| c.network.ntp.clone())
                .unwrap_or_default()
        };
        let want = servers(&device_ntp, &t.ntp, default_gateway().as_deref());
        if want != self.running && !want.is_empty() {
            let _ = run("killall", &["-q", "ntpd"]);
            let _ = std::fs::remove_file(NTP_STATE);
            let mut args: Vec<&str> = Vec::new();
            for s in &want {
                args.push("-p");
                args.push(s);
            }
            if std::path::Path::new(NTP_HOOK).exists() {
                args.push("-S");
                args.push(NTP_HOOK);
            }
            match run("ntpd", &args) {
                Ok(_) => shared.agent_log(format!("NTP from {}", want.join(", "))),
                Err(e) => shared.agent_log(format!("ntpd: {e}")),
            }
            self.running = want;
        }
        self.refresh(shared);
    }

    /// Updates the clock label shown on the status pages.
    pub fn refresh(&self, shared: &Shared) {
        let mut g = shared.lock();
        if ntp_synced() {
            g.time_source = format!("NTP ({})", self.running.join(", "));
        } else if now() < CLOCK_FLOOR {
            g.time_source = "unset".into();
        } else if g.time_source.is_empty() || g.time_source.starts_with("NTP") {
            g.time_source = if self.running.is_empty() {
                "set (no NTP server)".into()
            } else {
                "waiting for NTP".into()
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::servers;

    #[test]
    fn picks_device_then_site_and_resolves_gateway() {
        let site = vec!["gateway".to_string(), "pool.ntp.org".to_string()];
        assert_eq!(
            servers("", &site, Some("192.0.2.1")),
            ["192.0.2.1", "pool.ntp.org"]
        );
        assert_eq!(servers("", &site, None), ["pool.ntp.org"]);
        assert_eq!(
            servers("192.0.2.9, time.example", &site, None),
            ["192.0.2.9", "time.example"]
        );
    }
}
