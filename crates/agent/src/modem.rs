//! Resolve automatic serial ports before starting MMDVM-Host. No RF commands.
use dmrboot_core::{
    DeviceConfig, DeviceRole, DisplayKind, ModemConnection, ModemProtocol, PiModel,
};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const ALIAS: &str = "/dev/mmdvm-uart";
const DT: &str = "/sys/firmware/devicetree/base";

pub fn automatic(c: &DeviceConfig) -> bool {
    c.role == DeviceRole::Mmdvm && c.modem.protocol == ModemProtocol::Uart && c.modem.port == "auto"
}

fn alias(name: &str) -> Option<PathBuf> {
    let raw = fs::read(format!("{DT}/aliases/{name}")).ok()?;
    let text = std::str::from_utf8(&raw).ok()?.trim_end_matches('\0');
    fs::canonicalize(format!("{DT}{text}")).ok()
}

fn gpio_node(name: &str, model: PiModel) -> bool {
    let Ok(node) = fs::canonicalize(format!("/sys/class/tty/{name}/device/of_node")) else {
        return false;
    };
    match model {
        PiModel::Pi3BPlus | PiModel::Pi4 | PiModel::Zero2W => {
            alias("serial0").as_ref() == Some(&node) && alias("uart0").as_ref() == Some(&node)
        }
        // Pi 5 serial0 may be the dedicated debug UART. RP1 UART0 is at 0x30000.
        PiModel::Pi5 => {
            node.file_name().is_some_and(|n| n == "serial@30000")
                && (alias("uart0").is_none() || alias("uart0").as_ref() == Some(&node))
        }
        _ => false,
    }
}

fn candidates(c: &DeviceConfig) -> Vec<PathBuf> {
    let model = fs::read_to_string(format!("{DT}/model")).unwrap_or_default();
    let model = PiModel::from_model_string(&model);
    let display = match c.display.kind {
        DisplayKind::Nextion => Some(&c.display.nextion.port),
        DisplayKind::TftSurenoo => Some(&c.display.tft.port),
        _ => None,
    };
    let reserved = display.and_then(|p| fs::canonicalize(p).ok());
    let mut gpio = Vec::new();
    let mut usb = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/tty") {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = PathBuf::from(format!("/dev/{name}"));
            if !fs::metadata(&path).is_ok_and(|m| m.file_type().is_char_device())
                || reserved.as_ref() == Some(&path)
            {
                continue;
            }
            if c.modem.connection == ModemConnection::Gpio
                && name.starts_with("ttyAMA")
                && gpio_node(&name, model)
            {
                gpio.push(path);
            } else if name.starts_with("ttyUSB") || name.starts_with("ttyACM") {
                usb.push(path);
            }
        }
    }
    gpio.sort();
    usb.sort();
    gpio.extend(usb);
    gpio
}

fn speed(baud: u32) -> Option<libc::speed_t> {
    match baud {
        9600 => Some(libc::B9600),
        19200 => Some(libc::B19200),
        38400 => Some(libc::B38400),
        57600 => Some(libc::B57600),
        115200 => Some(libc::B115200),
        230400 => Some(libc::B230400),
        _ => None,
    }
}

fn version_frame(buf: &[u8]) -> bool {
    buf.iter().enumerate().any(|(i, b)| {
        if *b != 0xe0 {
            return false;
        }
        let Some(&len) = buf.get(i + 1) else {
            return false;
        };
        let len = usize::from(len);
        len >= 5 && i + len <= buf.len() && buf[i + 2] == 0 && matches!(buf[i + 3], 1 | 2)
    })
}

fn probe(path: &Path, baud: libc::speed_t) -> std::io::Result<bool> {
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(path)?;
    let fd = f.as_raw_fd();
    // Save and restore tty configuration. This runs before MMDVM-Host starts.
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut raw = original;
    unsafe {
        libc::cfmakeraw(&mut raw);
        raw.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::CSTOPB | libc::CRTSCTS);
        raw.c_cflag |= libc::CS8 | libc::CREAD | libc::CLOCAL;
        if libc::cfsetispeed(&mut raw, baud) != 0
            || libc::cfsetospeed(&mut raw, baud) != 0
            || libc::tcsetattr(fd, libc::TCSANOW, &raw) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    let result = (|| {
        let mut data = Vec::new();
        let start = Instant::now();
        let mut last = None;
        while start.elapsed() < Duration::from_secs(3) {
            if last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(800)) {
                match f.write_all(&[0xe0, 3, 0]) {
                    Ok(()) => last = Some(Instant::now()),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
            }
            let mut bytes = [0; 256];
            match f.read(&mut bytes) {
                Ok(n) => {
                    data.extend_from_slice(&bytes[..n]);
                    if version_frame(&data) {
                        return Ok(true);
                    }
                    if data.len() > 4096 {
                        data.drain(..2048);
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        Ok(false)
    })();
    unsafe {
        libc::tcsetattr(fd, libc::TCSANOW, &original);
    }
    result
}

pub fn detect(c: &DeviceConfig) -> Result<PathBuf, String> {
    let baud =
        speed(c.modem.speed).ok_or("unsupported automatic UART speed; select an explicit port")?;
    // Never remove a real device or unrelated file.
    match fs::symlink_metadata(ALIAS) {
        Ok(m) if m.file_type().is_symlink() => fs::remove_file(ALIAS).map_err(|e| e.to_string())?,
        Ok(_) => return Err(format!("{ALIAS} is not a symlink")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let ports = candidates(c);
    if ports.is_empty() {
        return Err(
            "no eligible UART; check GPIO overlay, SD boot configuration or USB connection".into(),
        );
    }
    for path in ports.iter().take(8) {
        if probe(path, baud).unwrap_or(false) {
            symlink(path, ALIAS).map_err(|e| e.to_string())?;
            return Ok(path.clone());
        }
    }
    Err("no eligible serial port answered MMDVM GET_VERSION".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_response_requires_complete_frame() {
        assert!(version_frame(&[0xe0, 5, 0, 1, b'M']));
        assert!(version_frame(&[0, 0xe0, 5, 0, 2, b'M']));
        assert!(!version_frame(&[0xe0, 3, 0]));
        assert!(!version_frame(&[0xe0, 6, 0, 1, b'M']));
        assert!(!version_frame(&[0xe0, 5, 1, 1, b'M']));
    }
}
