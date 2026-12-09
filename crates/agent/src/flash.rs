//! Modem firmware flashing and modem detection.
//!
//! GPIO boards: BOOT0 high and a RESET pulse through the GPIO character device
//! put the STM32 into its serial bootloader, then `stm32flash` writes and
//! verifies. USB boards: `upload-reset` then `dfu-util`. None of this is
//! verified on hardware yet.

use std::thread;
use std::time::Duration;

use dmrboot_core::profiles::FlashMethod;
use gpio_cdev::{Chip, LineHandle, LineRequestFlags};

use crate::state::Shared;
use crate::sys::{now, run};

const FW_DIR: &str = "/run/dmrboot/fw";

fn gpio_chip() -> Result<Chip, String> {
    if let Ok(chips) = gpio_cdev::chips() {
        for chip in chips.flatten() {
            let l = chip.label().to_string();
            if l.contains("pinctrl-bcm2711")
                || l.contains("pinctrl-bcm2835")
                || l.contains("pinctrl-rp1")
            {
                return Ok(chip);
            }
        }
    }
    Chip::new("/dev/gpiochip0").map_err(|e| format!("no GPIO chip: {e}"))
}

fn line(chip: &mut Chip, offset: u32, initial: u8) -> Result<LineHandle, String> {
    chip.get_line(offset)
        .and_then(|l| l.request(LineRequestFlags::OUTPUT, initial, "dmrboot-flash"))
        .map_err(|e| format!("GPIO{offset}: {e}"))
}

fn pulse_reset(reset: &LineHandle) -> Result<(), String> {
    reset.set_value(0).map_err(|e| e.to_string())?;
    thread::sleep(Duration::from_millis(100));
    reset.set_value(1).map_err(|e| e.to_string())?;
    thread::sleep(Duration::from_millis(400));
    Ok(())
}

fn flash_serial(
    file: &str,
    port: &str,
    boot0: u32,
    reset: u32,
    baud: u32,
    out: &mut String,
) -> Result<(), String> {
    let mut chip = gpio_chip()?;
    let boot = line(&mut chip, boot0, 1)?;
    let rst = line(&mut chip, reset, 1)?;
    out.push_str(&format!(
        "bootloader: BOOT0 GPIO{boot0} high, pulse RESET GPIO{reset}\n"
    ));
    pulse_reset(&rst)?;
    let res = run(
        "stm32flash",
        &["-v", "-b", &baud.to_string(), "-w", file, port],
    );
    out.push_str("leaving bootloader: BOOT0 low, pulse RESET\n");
    let _ = boot.set_value(0);
    let _ = pulse_reset(&rst);
    match res {
        Ok(text) => {
            out.push_str(&text);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn flash_dfu(
    file: &str,
    port: &str,
    vid_pid: &str,
    alt: u8,
    out: &mut String,
) -> Result<(), String> {
    match run("upload-reset", &[port, "750"]) {
        Ok(t) => out.push_str(&t),
        Err(e) => out.push_str(&format!("upload-reset: {e} (continuing)\n")),
    }
    thread::sleep(Duration::from_millis(1500));
    let text = run(
        "dfu-util",
        &["-d", vid_pid, "-a", &alt.to_string(), "-D", file, "-R"],
    )?;
    out.push_str(&text);
    Ok(())
}

/// Restarts the mode programs and waits for MMDVMHost to report the modem.
pub fn detect(shared: &Shared) -> String {
    {
        let mut g = shared.lock();
        g.modem_info.clear();
        g.generation += 1;
        if g.config.is_none() {
            return "no configuration yet; MMDVMHost is not running".into();
        }
    }
    let start = now();
    while now() - start < 25 {
        thread::sleep(Duration::from_secs(1));
        let info = shared.lock().modem_info.clone();
        if !info.is_empty() {
            return info;
        }
    }
    "the modem did not answer within 25 s (check the port, overlay and board)".into()
}

fn safe_name(name: &str) -> String {
    let n: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(80)
        .collect();
    if n.is_empty() || n.starts_with('.') {
        "firmware.bin".into()
    } else {
        n
    }
}

/// Stops the modes, flashes, restarts the modes and reports the modem version.
pub fn flash(
    shared: &Shared,
    method: &FlashMethod,
    port: &str,
    name: &str,
    data: &[u8],
) -> (bool, String) {
    let mut out = String::new();
    if port == "auto" || port == "/dev/mmdvm-uart" {
        return (
            false,
            "Select an explicit verified modem port before flashing firmware".into(),
        );
    }
    if *method == FlashMethod::Manual {
        return (false, "this board profile is flashed by hand".into());
    }
    if let Err(e) = std::fs::create_dir_all(FW_DIR) {
        return (false, format!("cannot create {FW_DIR}: {e}"));
    }
    let file = format!("{FW_DIR}/{}", safe_name(name));
    if let Err(e) = std::fs::write(&file, data) {
        return (false, format!("cannot write {file}: {e}"));
    }
    shared.agent_log(format!(
        "flashing {} on {port}; stopping modes",
        safe_name(name)
    ));
    shared.lock().paused = true;
    thread::sleep(Duration::from_secs(3)); // supervisor stops the programs within a second

    let res = match method {
        FlashMethod::SerialGpio {
            boot0_gpio,
            reset_gpio,
            baud,
        } => flash_serial(&file, port, *boot0_gpio, *reset_gpio, *baud, &mut out),
        FlashMethod::Dfu { vid_pid, alt } => flash_dfu(&file, port, vid_pid, *alt, &mut out),
        FlashMethod::Manual => Err("manual".into()),
    };
    shared.lock().paused = false;
    let ok = res.is_ok();
    if let Err(e) = res {
        out.push_str(&format!("\nFAILED: {e}\n"));
    }
    shared.agent_log(format!(
        "flash {}; restarting modes",
        if ok { "finished" } else { "failed" }
    ));
    out.push_str(&format!("modem after restart: {}\n", detect(shared)));
    let _ = std::fs::remove_file(&file);
    let tail: String = out
        .chars()
        .rev()
        .take(6000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (ok, tail)
}
