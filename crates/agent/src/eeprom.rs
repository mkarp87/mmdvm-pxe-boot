//! Read the bootloader's cached config without accessing or writing SPI flash.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use dmrboot_core::eeprom::EepromStatus;
use dmrboot_core::PiModel;

const DT: &str = "/sys/firmware/devicetree/base";

fn read_config() -> Option<String> {
    let alias = fs::read_to_string(format!("{DT}/aliases/blconfig")).ok()?;
    let node = alias.trim_end_matches('\0').strip_prefix('/')?;
    let path = fs::canonicalize(Path::new(DT).join(node)).ok()?;
    for device in fs::read_dir("/sys/bus/nvmem/devices").ok()?.flatten() {
        let dev = device.path();
        if fs::canonicalize(dev.join("of_node")).ok().as_ref() != Some(&path) {
            continue;
        }
        let mut data = Vec::new();
        fs::File::open(dev.join("nvmem"))
            .ok()?
            .take(16 * 1024 + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() > 16 * 1024 {
            return None;
        }
        // The reserved memory config is a NUL-terminated text string.
        let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
        return String::from_utf8(data[..end].to_vec()).ok();
    }
    None
}

fn timestamp() -> Option<u64> {
    let base = PathBuf::from(DT).join("chosen/bootloader");
    let bytes = fs::read(base.join("build_timestamp")).ok()?;
    match bytes.len() {
        4 => Some(u64::from(u32::from_be_bytes(bytes.try_into().ok()?))),
        8 => Some(u64::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
    .filter(|v| *v > 0)
}

/// The running firmware configuration is fixed for this boot. Cache the read
/// once, outside the shared agent lock. A new boot creates a new process.
pub fn status(model: &str) -> Option<EepromStatus> {
    if !matches!(
        PiModel::from_model_string(model),
        PiModel::Pi4 | PiModel::Pi5
    ) {
        return None;
    }
    static STATUS: std::sync::OnceLock<EepromStatus> = std::sync::OnceLock::new();
    Some(
        STATUS
            .get_or_init(|| {
                let mut result = EepromStatus {
                    build_timestamp: timestamp(),
                    boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    ..EepromStatus::default()
                };
                let config = read_config()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| (s, "device tree / nvmem"))
                    .or_else(|| {
                        // Older firmware can provide the same data by mailbox.
                        // Use a bounded command; stock images may lack vcgencmd.
                        crate::sys::run("timeout", &["3", "vcgencmd", "bootloader_config"])
                            .ok()
                            .map(|s| (s, "vcgencmd"))
                    });
                if let Some((config, source)) = config.filter(|(text, _)| {
                    text.lines().any(|line| {
                        let line = line.trim();
                        !line.starts_with('#') && line.contains('=')
                    })
                }) {
                    result.config_source = source.into();
                    result.read_config(&config);
                }
                result
            })
            .clone(),
    )
}
