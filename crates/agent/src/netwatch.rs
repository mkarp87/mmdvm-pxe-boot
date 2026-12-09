//! Keeps a Pi from sitting forever without a network.
//!
//! - No contact with the boot server 2 minutes after start: write a boot log
//!   (kernel log, interfaces, USB devices, agent log) to the SD card, so it
//!   can be read on a computer.
//! - No wired Ethernet interface at all 3 minutes after start (Linux started
//!   without its USB bus, as after a failed U-Boot handover): write the log
//!   and restart. The boot server notices the failed boot and starts this Pi
//!   without U-Boot next time.

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use dmrboot_core::PiModel;

use crate::sd;
use crate::state::Shared;
use crate::sys;

const LOG_AFTER_SECS: u64 = 120;
const REBOOT_AFTER_SECS: u64 = 180;

pub fn run(shared: Shared) {
    wait_uptime(LOG_AFTER_SECS);
    if shared.lock().last_server_contact == 0 {
        save_log(&shared, "the boot server was not reached within 2 minutes");
    }

    wait_uptime(REBOOT_AFTER_SECS);
    let model = PiModel::from_model_string(&shared.lock().id.model);
    if !has_builtin_ethernet(model) || wired_interface_present(Path::new("/sys/class/net")) {
        return;
    }
    if shared.lock().last_server_contact != 0 {
        return;
    }
    shared.agent_log("network: no wired Ethernet interface after 3 minutes; restarting");
    save_log(
        &shared,
        "no wired Ethernet interface after 3 minutes; restarting",
    );
    thread::sleep(Duration::from_secs(2));
    if let Err(e) = sys::reboot(false) {
        shared.agent_log(format!("network: {e}"));
    }
}

fn has_builtin_ethernet(model: PiModel) -> bool {
    matches!(model, PiModel::Pi3BPlus | PiModel::Pi4 | PiModel::Pi5)
}

/// A network interface backed by hardware that is not Wi-Fi.
pub fn wired_interface_present(class_net: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(class_net) else {
        return false;
    };
    rd.flatten().any(|e| {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        name != "lo" && p.join("device").exists() && !p.join("wireless").exists()
    })
}

fn uptime_secs() -> u64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|f| f as u64)
        .unwrap_or(0)
}

fn wait_uptime(secs: u64) {
    loop {
        let up = uptime_secs();
        if up >= secs {
            return;
        }
        thread::sleep(Duration::from_secs((secs - up).min(10)));
    }
}

fn command(name: &str, args: &[&str]) -> String {
    match Command::new(name).args(args).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).to_string();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            s
        }
        Err(e) => format!("({name}: {e})\n"),
    }
}

fn list(dir: &str) -> String {
    match std::fs::read_dir(dir) {
        Ok(rd) => {
            let mut v: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            v.sort();
            v.join(" ") + "\n"
        }
        Err(e) => format!("({dir}: {e})\n"),
    }
}

fn save_log(shared: &Shared, reason: &str) {
    let (agent_log, serial, image) = {
        let g = shared.lock();
        (
            g.log.iter().cloned().collect::<Vec<_>>().join("\n"),
            g.id.serial.clone(),
            g.id.image_version.clone(),
        )
    };
    let mut s = String::new();
    s.push_str(&format!(
        "dmrboot boot log\nreason: {reason}\nserial: {serial}\nimage: {image}\nuptime: {} s\n",
        uptime_secs()
    ));
    s.push_str("\n== /proc/cmdline ==\n");
    s.push_str(&std::fs::read_to_string("/proc/cmdline").unwrap_or_default());
    s.push_str("\n== network interfaces (/sys/class/net) ==\n");
    s.push_str(&list("/sys/class/net"));
    s.push_str("\n== USB devices (/sys/bus/usb/devices) ==\n");
    s.push_str(&list("/sys/bus/usb/devices"));
    s.push_str("\n== ip addr ==\n");
    s.push_str(&command("ip", &["addr"]));
    s.push_str("\n== agent log ==\n");
    s.push_str(&agent_log);
    s.push_str("\n\n== kernel log (dmesg) ==\n");
    s.push_str(&command("dmesg", &[]));
    match sd::write_boot_log(s.as_bytes()) {
        Ok(()) => shared.agent_log(format!(
            "boot log written to the SD card ({})",
            sd::BOOT_LOG
        )),
        Err(e) => shared.agent_log(format!("boot log not written to the SD card: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_wired_but_not_wifi_or_loopback() {
        let d = std::env::temp_dir().join(format!("netwatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("lo")).unwrap();
        std::fs::create_dir_all(d.join("wlan0/device")).unwrap();
        std::fs::create_dir_all(d.join("wlan0/wireless")).unwrap();
        assert!(!wired_interface_present(&d));
        std::fs::create_dir_all(d.join("eth0/device")).unwrap();
        assert!(wired_interface_present(&d));
        let _ = std::fs::remove_dir_all(&d);
    }
}
