//! Layout of a DMRBOOT SD card with two image slots.
//!
//! ```text
//! (one FAT32 partition, label DMRBOOT)
//! bootcode.bin start*.elf fixup*.dat   boot firmware, shared by both slots
//! config.txt    normal boot: ends with "include slot.txt"
//! tryboot.txt   one-shot trial boot (Pi 4/5): ends with "include tryslot.txt"
//! slot.txt      "os_prefix=slot-a/": the slot that boots normally (main)
//! tryslot.txt   "os_prefix=slot-b/": the other slot
//! slot-a/       kernel8.img initramfs.cpio.gz *.dtb overlays/ cmdline.txt
//! slot-b/       the same, another image version (or empty)
//! card.json enroll.json device.json
//! ```
//!
//! The firmware applies `os_prefix` to the kernel, initramfs, cmdline.txt,
//! device trees and overlays, so each slot is a complete OS. `slot.txt` is
//! a fixed-size file smaller than one sector, so switching slots is a single
//! sector write. After `reboot "0 tryboot"` a Pi 4 or Pi 5 reads
//! `tryboot.txt` once; any later reboot (watchdog, power cut) boots the main
//! slot again. That is the automatic rollback.

use std::net::Ipv4Addr;

use crate::boot::{cmdline_txt, config_txt_mode, BootParams, UbootMode, INITRAMFS, KERNEL, UBOOT};
use crate::model::DeviceConfig;

/// Settings U-Boot imports from the card (Pi 3B+): where the server is, the
/// command line of each slot and the script that tries the network first and
/// the card second. U-Boot only reads it; a card without it boots as before.
pub const UBOOT_ENV_FILE: &str = "dmrboot.env";
/// Per slot: SHA-256 of that slot's kernel and image, which U-Boot checks
/// before it boots the card.
pub const SUMS_FILE: &str = "dmrsums.env";
/// Independent Pi 3B+ firmware/U-Boot target, not a third full OS image.
pub const RECOVERY_DIR: &str = "slot-c";
/// Two bytes: count and its bitwise complement. Zero means confirmed.
pub const ATTEMPT_FILE: &str = "dmrattempt.bin";
pub const MAX_ATTEMPTS: u8 = 2;
pub fn attempt_record(count: u8) -> [u8; 2] {
    [count, !count]
}
pub fn parse_attempt(bytes: &[u8]) -> Option<u8> {
    if bytes.len() == 2 && bytes[0] <= MAX_ATTEMPTS && bytes[1] == !bytes[0] {
        Some(bytes[0])
    } else {
        None
    }
}
/// Files the recovery loader needs before either OS slot can be read.
pub fn is_recovery_file(rel: &str) -> bool {
    rel == UBOOT || (!rel.contains('/') && rel.ends_with(".dtb")) || rel.starts_with("overlays/")
}

pub const SLOT_FILE: &str = "slot.txt";
pub const TRYSLOT_FILE: &str = "tryslot.txt";
/// `slot.txt` and `tryslot.txt` are always this long.
pub const POINTER_LEN: usize = 128;

/// Card layout version written in `card.json` (older cards have 0).
pub const LAYOUT_SLOTS: u32 = 2;

pub fn slot_dir(slot: char) -> String {
    format!("slot-{slot}")
}

pub fn other_slot(slot: char) -> char {
    if slot == 'a' {
        'b'
    } else {
        'a'
    }
}

/// Boot firmware stays in the root of the card; everything else in an image
/// set goes into a slot.
pub fn is_root_firmware(rel: &str) -> bool {
    !rel.contains('/')
        && (rel == "bootcode.bin"
            || (rel.starts_with("start") && rel.ends_with(".elf"))
            || (rel.starts_with("fixup") && rel.ends_with(".dat")))
}

/// Files of an image set that the card does not take as they are.
pub fn is_generated(rel: &str) -> bool {
    matches!(rel, "config.txt" | "cmdline.txt" | "manifest.json")
}

/// Content of `slot.txt` / `tryslot.txt`.
pub fn slot_pointer(slot: char) -> Vec<u8> {
    let mut s = format!(
        "os_prefix={}/\n# written by mmdvm-pxe-boot\n#",
        slot_dir(slot)
    );
    while s.len() < POINTER_LEN - 1 {
        s.push(' ');
    }
    s.push('\n');
    s.into_bytes()
}

/// Reads the slot from a `slot.txt` / `tryslot.txt`.
pub fn parse_pointer(data: &[u8]) -> Option<char> {
    let s = std::str::from_utf8(data).ok()?;
    let v = s
        .lines()
        .find_map(|l| l.trim().strip_prefix("os_prefix="))?
        .trim();
    match v {
        "slot-a/" => Some('a'),
        "slot-b/" => Some('b'),
        _ => None,
    }
}

/// `config.txt` (`tryboot = false`) or `tryboot.txt` (`tryboot = true`).
/// With `uboot` a Pi 3B+ starts the slot's `u-boot.bin`, so every slot in
/// use must hold one.
pub fn card_config_txt(
    config: Option<&DeviceConfig>,
    p: &BootParams,
    tryboot: bool,
    uboot: bool,
) -> String {
    let mut s = config_txt_mode(
        config,
        p,
        if uboot {
            UbootMode::Card
        } else {
            UbootMode::None
        },
    );
    if !s.ends_with("[all]\n") {
        s.push_str("[all]\n");
    }
    s.push_str(&format!(
        "include {}\n",
        if tryboot { TRYSLOT_FILE } else { SLOT_FILE }
    ));
    s
}

/// New cards have a loader and firmware DTBs independent of either OS slot.
/// Pi 4/5 keep their existing firmware trial boot layout.
pub fn recovery_card_config_txt(
    config: Option<&DeviceConfig>,
    p: &BootParams,
    tryboot: bool,
) -> String {
    let mut s = card_config_txt(config, p, tryboot, true);
    // U-Boot's driver for the Pi 3's default SD controller (sdhost) fails with
    // "Card did not respond to voltage select" even though the firmware read
    // the card. The `mmc` overlay moves the SD slot to the Arasan controller,
    // which U-Boot's SDHCI driver handles. (Cards only; network boot is
    // unaffected.)
    s.push_str(
        "[pi3]\nos_prefix=slot-c/\nkernel=u-boot.bin\ndtparam=watchdog=off\ndtoverlay=mmc\n[all]\n",
    );
    s
}

/// `slot-X/cmdline.txt`: the normal line plus which slot booted.
pub fn slot_cmdline(config: Option<&DeviceConfig>, p: &BootParams, slot: char) -> String {
    let line = cmdline_txt(config, p);
    format!("{} dmrboot.slot={slot}\n", line.trim_end())
}

/// Contents of [`SUMS_FILE`] for a slot.
pub fn slot_sums(kernel_sha256: &str, initramfs_sha256: &str) -> String {
    format!("khash={kernel_sha256}\nihash={initramfs_sha256}\n")
}

/// One step of a card's boot order, run by U-Boot on a Pi 3B+.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootStep {
    /// Boot the server's image over HTTP (network boot from the boot server).
    Net,
    /// Slot 1: the card's main slot (`slot.txt`), the current image.
    Main,
    /// Slot 2: the other slot, usually the previous image.
    Spare,
}

impl BootStep {
    pub fn as_str(self) -> &'static str {
        match self {
            BootStep::Net => "net",
            BootStep::Main => "main",
            BootStep::Spare => "spare",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            BootStep::Net => "Network (PXE)",
            BootStep::Main => "Slot 1",
            BootStep::Spare => "Slot 2",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "net" => Some(BootStep::Net),
            "main" => Some(BootStep::Main),
            "spare" => Some(BootStep::Spare),
            _ => None,
        }
    }
}

/// Site default: the network first, then slot 1, then slot 2.
pub const DEFAULT_BOOT_ORDER: &str = "net,main,spare";
/// Every order offered in the admin UI.
pub const BOOT_ORDERS: [&str; 6] = [
    "net,main,spare",
    "net,spare,main",
    "main,net,spare",
    "main,spare,net",
    "spare,main,net",
    "spare,net,main",
];

/// The steps of an order string; unknown or repeated steps are dropped and
/// an empty result means the default order.
pub fn parse_boot_order(s: &str) -> Vec<BootStep> {
    let mut v: Vec<BootStep> = Vec::new();
    for step in s.split(',').filter_map(BootStep::parse) {
        if !v.contains(&step) {
            v.push(step);
        }
    }
    if v.is_empty() && s.trim() != DEFAULT_BOOT_ORDER {
        return parse_boot_order(DEFAULT_BOOT_ORDER);
    }
    v
}

/// Canonical form of an order string (as stored and compared).
pub fn normalize_boot_order(s: &str) -> String {
    parse_boot_order(s)
        .iter()
        .map(|b| b.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// "Network (PXE) → Slot 1 → Slot 2".
pub fn boot_order_label(s: &str) -> String {
    parse_boot_order(s)
        .iter()
        .map(|b| b.label())
        .collect::<Vec<_>>()
        .join(" → ")
}

/// The card's U-Boot settings: tries the steps of `order` one after the
/// other (network, slot 1, slot 2). Compiled-in U-Boot network fallback
/// remains available if this environment is unreadable.
/// Only new U-Boot builds enable persistent attempt tracking; legacy binaries
/// can still use the local-first order without requiring unavailable commands.
pub fn card_uboot_env(
    args_a: &str,
    args_b: &str,
    server: (Ipv4Addr, u16),
    order: &[BootStep],
) -> String {
    let (ip, port) = server;
    let mut s = String::new();
    s.push_str("# Generated by mmdvm-pxe-boot; boot order from the admin UI.\n");
    s.push_str("dmr_dev=mmc 0:1\n");
    s.push_str(&format!("httpdstp={port}\n"));
    s.push_str(
        "kernel_addr_r=0x00200000\nkernel_comp_addr_r=0x08000000\nramdisk_addr_r=0x10000000\n",
    );
    s.push_str(&format!("dmr_args_a={}\n", args_a.trim_end()));
    s.push_str(&format!("dmr_args_b={}\n", args_b.trim_end()));
    s.push_str(&format!(concat!(
        "dmr_net=setenv autoload no; setenv netretry no; usb start; sleep 5; ",
        "for i in 1 2; do if dhcp; then if wget ${{scriptaddr}} {ip}:/boot/${{serial#}}/{env}; then ",
        "setenv dmr_boot; if env import -t ${{scriptaddr}} ${{filesize}}; then ",
        "if test -n \"${{dmr_boot}}\"; then run dmr_boot; fi; fi; fi; fi; ",
        "echo dmrboot: HTTP recovery attempt ${{i}} failed; usb reset; sleep 3; done\n"
    ), ip=ip, env=crate::boot::UBOOT_ENV));
    // A missing attempt file is permitted on legacy cards. A corrupt record or
    // failed write is not trusted. Read back the record before handing off.
    s.push_str(concat!(
        "dmr_attempt=setenv dmr_allowed 0; setenv dmr_count 0; ",
        "if fatload ${dmr_dev} ${scriptaddr} ${os_prefix}dmrattempt.bin 3; then ",
        "setenv dmr_count bad; if test \"${filesize}\" = \"2\"; then ",
        "setexpr.b dmr_count *${scriptaddr}; setexpr dmr_second ${scriptaddr} + 1; ",
        "setexpr.b dmr_inverse *${dmr_second}; setexpr dmr_check ${dmr_count} ^ ff; ",
        "if test \"${dmr_inverse}\" != \"${dmr_check}\"; then setenv dmr_count bad; fi; fi; fi; ",
        "if test \"${dmr_count}\" = \"0\" || test \"${dmr_count}\" = \"1\"; then ",
        "setexpr dmr_next ${dmr_count} + 1; setexpr dmr_inv ${dmr_next} ^ ff; ",
        "setexpr dmr_second ${scriptaddr} + 1; mw.b ${scriptaddr} ${dmr_next} 1; mw.b ${dmr_second} ${dmr_inv} 1; ",
        "if fatwrite ${dmr_dev} ${scriptaddr} ${os_prefix}dmrattempt.bin 2; then ",
        "if fatload ${dmr_dev} ${scriptaddr} ${os_prefix}dmrattempt.bin 3; then ",
        "if test \"${filesize}\" = \"2\"; then setexpr.b dmr_read *${scriptaddr}; setexpr.b dmr_readinv *${dmr_second}; ",
        "if test \"${dmr_read}\" = \"${dmr_next}\" && test \"${dmr_readinv}\" = \"${dmr_inv}\"; then setenv dmr_allowed 1; fi; fi; fi; fi; fi\n"
    ));
    // Load and check sums before executing a kernel. No unchecked slot boots.
    s.push_str(concat!(
        "dmr_verify=setenv dmr_ok 0; if test -n \"${khash}\" && test -n \"${ihash}\"; then ",
        "if hash sha256 ${kernel_addr_r} ${ksize} kcalc && hash sha256 ${ramdisk_addr_r} ${isize} icalc; then ",
        "if test \"${kcalc}\" = \"${khash}\" && test \"${icalc}\" = \"${ihash}\"; then setenv dmr_ok 1; fi; fi; fi\n"
    ));
    s.push_str(&format!(concat!(
        "dmr_try=if test \"${{os_prefix}}\" = \"slot-a/\"; then setenv bootargs ${{dmr_args_a}}; ",
        "else setenv bootargs ${{dmr_args_b}}; fi; ",
        "setenv khash; setenv ihash; setenv dmr_allowed 1; ",
        "if test \"${{dmr_recovery_v2}}\" = \"yes\"; then run dmr_attempt; fi; ",
        "if test \"${{dmr_allowed}}\" = \"1\"; then ",
        "if load ${{dmr_dev}} ${{scriptaddr}} ${{os_prefix}}{sums} 400; then ",
        "if env import -t ${{scriptaddr}} ${{filesize}} khash ihash; then ",
        "if load ${{dmr_dev}} ${{kernel_addr_r}} ${{os_prefix}}{kernel}; then setenv ksize ${{filesize}}; ",
        "if load ${{dmr_dev}} ${{ramdisk_addr_r}} ${{os_prefix}}{initramfs}; then setenv isize ${{filesize}}; ",
        "run dmr_verify; if test \"${{dmr_ok}}\" = \"1\"; then setenv kernel_comp_size ${{ksize}}; ",
        "echo dmrboot: starting ${{os_prefix}} from the card; ",
        "usb stop; booti ${{kernel_addr_r}} ${{ramdisk_addr_r}}:${{isize}} ${{fdt_addr}}; ",
        "else echo dmrboot: ${{os_prefix}} failed its checksum; fi; fi; fi; fi; fi; ",
        "else echo dmrboot: ${{os_prefix}} boot attempt limit or state error; fi\n"
    ), sums=SUMS_FILE, kernel=KERNEL, initramfs=INITRAMFS));
    // If slot.txt is missing or invalid, both literal slot names remain usable.
    s.push_str(concat!(
        "dmr_pick=setenv os_prefix slot-a/; if load ${dmr_dev} ${scriptaddr} slot.txt 80; then ",
        "if env import -t ${scriptaddr} ${filesize} os_prefix; then echo dmrboot: slot 1 is ${os_prefix}; fi; fi; ",
        "if test \"${os_prefix}\" = \"slot-b/\"; then setenv dmr_primary slot-b/; setenv dmr_other slot-a/; ",
        "else setenv dmr_primary slot-a/; setenv dmr_other slot-b/; fi\n"
    ));
    let order = if order.is_empty() {
        parse_boot_order(DEFAULT_BOOT_ORDER)
    } else {
        order.to_vec()
    };
    let mut main = String::from("dmr_main=run dmr_pick; ");
    for step in &order {
        main.push_str(&format!("echo dmrboot: trying {}; ", step.label()));
        main.push_str(match step {
            BootStep::Net => "run dmr_net; ",
            BootStep::Main => "setenv os_prefix ${dmr_primary}; run dmr_try; ",
            BootStep::Spare => "setenv os_prefix ${dmr_other}; run dmr_try; ",
        });
    }
    main.push_str("echo dmrboot: boot order exhausted\n");
    s.push_str(&main);
    s
}

/// A slot can start U-Boot when its folder holds this file.
pub const SLOT_UBOOT_FILE: &str = UBOOT;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::BootSource;

    #[test]
    fn pointer_is_fixed_size_and_parses() {
        for s in ['a', 'b'] {
            let p = slot_pointer(s);
            assert_eq!(p.len(), POINTER_LEN);
            assert_eq!(parse_pointer(&p), Some(s));
        }
        assert_eq!(parse_pointer(b"os_prefix=other/\n"), None);
    }

    #[test]
    fn attempt_record_detects_corruption() {
        for n in 0..=MAX_ATTEMPTS {
            assert_eq!(parse_attempt(&attempt_record(n)), Some(n));
        }
        assert_eq!(parse_attempt(&[1, 1]), None);
        assert_eq!(parse_attempt(&[3, !3]), None);
        assert_eq!(parse_attempt(&[0]), None);
    }

    #[test]
    fn firmware_split() {
        assert!(is_root_firmware("start4.elf"));
        assert!(is_root_firmware("fixup.dat"));
        assert!(is_root_firmware("bootcode.bin"));
        assert!(!is_root_firmware("kernel8.img"));
        assert!(!is_root_firmware("overlays/start.elf"));
        assert!(!is_root_firmware("bcm2711-rpi-4-b.dtb"));
    }

    #[test]
    fn config_includes_pointer() {
        let p = BootParams {
            serial: "9f3a21c7",
            server_url: "http://203.0.113.10:8082",
            source: BootSource::Sd,
            light: false,
            uboot: false,
        };
        assert!(card_config_txt(None, &p, false, false).ends_with("[all]\ninclude slot.txt\n"));
        assert!(card_config_txt(None, &p, true, false).ends_with("include tryslot.txt\n"));
        let c = slot_cmdline(None, &p, 'b');
        assert!(c.ends_with(
            "dmrboot.source=sd dmrboot.server=http://203.0.113.10:8082 dmrboot.slot=b\n"
        ));
    }

    #[test]
    fn uboot_card_config_and_env() {
        let p = BootParams {
            serial: "9f3a21c7",
            server_url: "http://203.0.113.10:8082",
            source: BootSource::Sd,
            light: false,
            uboot: false,
        };
        let plain = card_config_txt(None, &p, false, false);
        assert!(!plain.contains("u-boot.bin"));
        let c = card_config_txt(None, &p, false, true);
        // Only the Pi 3B+ starts U-Boot from its card.
        assert!(c.contains("[pi3]\nkernel=u-boot.bin\n"));
        assert!(!c.contains("[pi4]\nkernel=u-boot.bin"));
        assert!(c.contains("[pi4]\ninitramfs"));
        assert!(c.ends_with("[all]\ninclude slot.txt\n"));

        let env = card_uboot_env(
            "console=tty1 dmrboot.slot=a\n",
            "console=tty1 dmrboot.slot=b\n",
            ("203.0.113.10".parse().unwrap(), 8082),
            &parse_boot_order("net,main,spare"),
        );
        assert!(env.contains("httpdstp=8082\n"));
        assert!(env.contains("wget ${scriptaddr} 203.0.113.10:/boot/${serial#}/uboot.txt;"));
        assert!(env.contains("dmr_args_b=console=tty1 dmrboot.slot=b\n"));
        let main = env.lines().find(|l| l.starts_with("dmr_main=")).unwrap();
        let net = main.find("run dmr_net").unwrap();
        let one = main.find("os_prefix ${dmr_primary}").unwrap();
        let two = main.find("os_prefix ${dmr_other}").unwrap();
        assert!(net < one && one < two, "{main}");
        assert!(env.contains("usb stop; booti"));
        assert!(env.contains("fatwrite ${dmr_dev}"));
        assert!(recovery_card_config_txt(None, &p, false)
            .contains("[pi3]\nos_prefix=slot-c/\nkernel=u-boot.bin"));
        // Every line is name=value (U-Boot's text import) or a comment.
        for l in env.lines() {
            assert!(l.starts_with('#') || l.contains('='), "{l}");
        }
        assert_eq!(slot_sums("aa", "bb"), "khash=aa\nihash=bb\n");
    }

    #[test]
    fn boot_orders_parse() {
        assert_eq!(normalize_boot_order(""), DEFAULT_BOOT_ORDER);
        assert_eq!(normalize_boot_order("junk"), DEFAULT_BOOT_ORDER);
        assert_eq!(normalize_boot_order("main, net,main"), "main,net");
        assert_eq!(boot_order_label("spare,net"), "Slot 2 → Network (PXE)");
        for o in BOOT_ORDERS {
            assert_eq!(normalize_boot_order(o), o);
        }
    }
}
