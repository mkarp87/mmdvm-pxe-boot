//! Reads identity and health from the system, applies network settings, and
//! small process helpers. Paths can be overridden with environment variables
//! so the agent can be exercised on a development machine.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use dmrboot_core::wire::{BootSource, Health};
use dmrboot_core::{normalize_serial, NetworkConfig};

pub fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim_matches(char::from(0)).trim().to_string())
}

/// Kernel command line as key=value pairs.
pub struct Cmdline(Vec<(String, String)>);

impl Cmdline {
    pub fn load() -> Self {
        let raw = read(&env("DMRBOOT_CMDLINE", "/proc/cmdline")).unwrap_or_default();
        Cmdline(
            raw.split_whitespace()
                .map(|t| match t.split_once('=') {
                    Some((k, v)) => (k.to_string(), v.to_string()),
                    None => (t.to_string(), String::new()),
                })
                .collect(),
        )
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    }
}

pub struct Identity {
    pub serial: String,
    pub mac: String,
    pub model: String,
    pub image_version: String,
    pub boot_source: BootSource,
    /// SD card slot this boot came from (`dmrboot.slot=`), if any.
    pub boot_slot: Option<char>,
}

pub fn identity(cmdline: &Cmdline) -> Identity {
    let serial = std::env::var("DMRBOOT_SERIAL")
        .ok()
        .or_else(|| read("/sys/firmware/devicetree/base/serial-number"))
        .or_else(|| {
            read("/proc/cpuinfo")?
                .lines()
                .find(|l| l.starts_with("Serial"))
                .and_then(|l| l.split(':').nth(1))
                .map(|s| s.trim().to_string())
        })
        .and_then(|s| normalize_serial(&s))
        .unwrap_or_else(|| "00000000".into());
    let mac = std::env::var("DMRBOOT_MAC")
        .ok()
        .or_else(|| {
            wired_interface()
                .or_else(wifi_interface)
                .and_then(|i| read(&format!("/sys/class/net/{i}/address")))
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    let model = std::env::var("DMRBOOT_MODEL")
        .ok()
        .or_else(|| read("/sys/firmware/devicetree/base/model"))
        .unwrap_or_else(|| "unknown".into());
    let image_version =
        read(&env("DMRBOOT_RELEASE_FILE", "/etc/dmrboot-release")).unwrap_or_else(|| "dev".into());
    let boot_source = match cmdline.get("dmrboot.source") {
        Some("net") => BootSource::Network,
        Some("sd") => BootSource::Sd,
        _ => BootSource::Unknown,
    };
    let boot_slot = match cmdline.get("dmrboot.slot") {
        Some("a") => Some('a'),
        Some("b") => Some('b'),
        _ => None,
    };
    Identity {
        boot_slot,
        serial,
        mac,
        model,
        image_version,
        boot_source,
    }
}

/// Where the SD card's boot partition is mounted (read-only), if any.
pub fn boot_dir() -> PathBuf {
    PathBuf::from(env("DMRBOOT_BOOT_DIR", "/boot"))
}

pub fn health() -> Health {
    let uptime_secs = read("/proc/uptime")
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|v| v as u64)
        .unwrap_or(0);
    let cpu_temp_c = read("/sys/class/thermal/thermal_zone0/temp")
        .and_then(|s| s.parse::<f32>().ok())
        .map(|v| v / 1000.0);
    let throttled = read("/sys/devices/platform/soc/soc:firmware/get_throttled")
        .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    let mut mem_total_kb = 0;
    let mut mem_available_kb = 0;
    if let Some(m) = read("/proc/meminfo") {
        for l in m.lines() {
            let v = l
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            if l.starts_with("MemTotal:") {
                mem_total_kb = v;
            } else if l.starts_with("MemAvailable:") {
                mem_available_kb = v;
            }
        }
    }
    Health {
        uptime_secs,
        cpu_temp_c,
        throttled,
        time_source: String::new(),
        mem_total_kb,
        mem_available_kb,
    }
}

pub fn hostname() -> String {
    read("/proc/sys/kernel/hostname").unwrap_or_default()
}

/// Prefer eth0, then other physical wired interfaces (not bridges/tunnels).
pub fn wired_interface() -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("device").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("eth") || n.starts_with("en"))
        .collect();
    names.sort_by_key(|n| (n != "eth0", n.clone()));
    names.into_iter().next()
}

/// The first hardware Wi-Fi interface, for Pis without Ethernet.
pub fn wifi_interface() -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("wireless").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names.into_iter().next()
}

/// First IPv4 address on the wired interface, or else on Wi-Fi.
pub fn eth0_address() -> Option<String> {
    let iface = wired_interface().or_else(wifi_interface)?;
    let out = Command::new("ip")
        .args(["-4", "-o", "addr", "show", &iface])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.split_whitespace()
        .skip_while(|w| *w != "inet")
        .nth(1)
        .and_then(|cidr| cidr.split('/').next())
        .map(|s| s.to_string())
}

pub fn run(cmd: &str, args: &[&str]) -> Result<String, String> {
    match Command::new(cmd).args(args).output() {
        Ok(o) => {
            let mut text = String::from_utf8_lossy(&o.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&o.stderr));
            if o.status.success() {
                Ok(text)
            } else {
                Err(format!("{cmd} {}: {}", args.join(" "), text.trim()))
            }
        }
        Err(e) => Err(format!("{cmd}: {e}")),
    }
}

pub fn prefix_len(mask: &str) -> Option<u32> {
    let m: Ipv4Addr = mask.trim().parse().ok()?;
    let v = u32::from(m);
    (v.leading_ones() + v.trailing_zeros() == 32).then_some(v.leading_ones())
}

/// Restarts the Pi. With `tryboot`, a Pi 4 or 5 boots `tryboot.txt` once
/// (the spare SD slot); any later restart boots the main slot again.
pub fn reboot(tryboot: bool) -> Result<(), String> {
    if !may_change_system() {
        return Err("restart skipped (DMRBOOT_APPLY_NETWORK=0)".into());
    }
    // SAFETY: plain system calls; the argument string outlives the call.
    unsafe { libc::sync() };
    if tryboot {
        const MAGIC1: libc::c_long = 0xfee1_dead;
        const MAGIC2: libc::c_long = 0x2812_1969;
        const RESTART2: libc::c_long = 0xa1b2_c3d4;
        let arg = c"0 tryboot";
        let r = unsafe { libc::syscall(libc::SYS_reboot, MAGIC1, MAGIC2, RESTART2, arg.as_ptr()) };
        if r != 0 {
            return Err(format!(
                "tryboot restart failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    } else {
        run("reboot", &[]).map(|_| ())
    }
}

/// Network changes are applied only when `DMRBOOT_APPLY_NETWORK` is not "0".
pub fn may_change_system() -> bool {
    env("DMRBOOT_APPLY_NETWORK", "1") != "0"
}

/// Applies hostname, static address, default route and DNS. Returns a note
/// for the log. Does nothing when the address is already in place.
pub fn apply_network(hostname_want: &str, net: &NetworkConfig) -> Vec<String> {
    let mut notes = Vec::new();
    if !may_change_system() {
        notes.push("network changes disabled (DMRBOOT_APPLY_NETWORK=0)".into());
        return notes;
    }
    if !hostname_want.is_empty() && hostname() != hostname_want {
        let _ = std::fs::write("/etc/hostname", format!("{hostname_want}\n"));
        match run("hostname", &[hostname_want]) {
            Ok(_) => notes.push(format!("hostname set to {hostname_want}")),
            Err(e) => notes.push(format!("hostname: {e}")),
        }
    }
    if net.is_static() {
        let Some(iface) = wired_interface() else {
            notes.push("no physical wired network interface found".into());
            return notes;
        };
        let addr = net.address.trim();
        if eth0_address().as_deref() != Some(addr) {
            match prefix_len(&net.netmask) {
                Some(p) => {
                    let _ = run("killall", &["-q", "udhcpc"]);
                    let cidr = format!("{addr}/{p}");
                    let steps: [(&str, Vec<&str>); 4] = [
                        ("ip", vec!["addr", "flush", "dev", &iface]),
                        ("ip", vec!["addr", "add", &cidr, "dev", &iface]),
                        ("ip", vec!["link", "set", &iface, "up"]),
                        (
                            "ip",
                            vec!["route", "replace", "default", "via", net.gateway.trim()],
                        ),
                    ];
                    let mut ok = true;
                    for (c, a) in steps.iter() {
                        if let Err(e) = run(c, a) {
                            notes.push(e);
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        notes.push(format!("static address {cidr} via {}", net.gateway.trim()));
                    }
                }
                None => notes.push(format!(
                    "bad netmask {:?}; staying on current address",
                    net.netmask
                )),
            }
        }
        if !net.dns.trim().is_empty() {
            let _ = std::fs::write(
                "/etc/resolv.conf",
                format!("nameserver {}\n", net.dns.trim()),
            );
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        assert_eq!(prefix_len("255.255.255.0"), Some(24));
        assert_eq!(prefix_len("255.255.255.252"), Some(30));
        assert_eq!(prefix_len("255.0.255.0"), None);
    }
}
