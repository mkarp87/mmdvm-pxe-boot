//! Automatic RX offset sweep with G4KLX's MMDVMCal.
//!
//! MMDVMCal is a keystroke program that needs a terminal, so it runs on a
//! pseudo terminal and this module types for it. The sweep works only on
//! boards where MMDVMCal can set the frequency (MMDVM_HS and similar): the
//! modem is moved a step at a time across the nominal receive frequency, a
//! radio transmits a DMR (or other) voice call at each step, and the bit
//! error rate MMDVMCal reports for that call is recorded. The step with the
//! lowest smoothed error rate is the suggested RXOffset.
//!
//! The mode programs are stopped for the duration (the modem port can only
//! be used by one program) and started again afterwards.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::state::Shared;
use crate::sys::env;

const LOG_LINES: usize = 40;
/// A result with fewer frames than this is a blip, not a measurement.
const MIN_FRAMES: u32 = 10;
const MAX_POINTS: u32 = 61;

#[derive(Clone, Default, Serialize)]
pub struct Point {
    pub freq: u32,
    pub ber: f32,
    pub frames: u32,
}

#[derive(Clone, Serialize)]
pub struct Best {
    pub freq: u32,
    pub offset: i64,
    pub ber: f32,
}

#[derive(Clone, Default, Serialize)]
pub struct State {
    /// idle, starting, waiting, done, stopped or error.
    pub phase: String,
    pub running: bool,
    pub message: String,
    pub nominal: u32,
    pub freq: u32,
    pub step: u32,
    pub total: u32,
    pub points: Vec<Point>,
    pub best: Option<Best>,
    pub log: Vec<String>,
    #[serde(skip)]
    stop: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    phase: String::new(),
    running: false,
    message: String::new(),
    nominal: 0,
    freq: 0,
    step: 0,
    total: 0,
    points: Vec::new(),
    best: None,
    log: Vec::new(),
    stop: false,
});

fn st() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn state_json() -> String {
    let mut s = st().clone();
    if s.phase.is_empty() {
        s.phase = "idle".into();
    }
    serde_json::to_string(&s).unwrap_or_else(|_| "{}".into())
}

pub fn request_stop() {
    st().stop = true;
}

pub struct Params {
    /// Sweep from nominal - range to nominal + range, in Hz.
    pub range: u32,
    pub step: u32,
    /// The MMDVMCal key for the BER mode: b DMR, j P25, n NXDN, J YSF, K D-STAR.
    pub mode: char,
}

impl Params {
    pub fn check(&self) -> Result<(), String> {
        if !matches!(self.mode, 'b' | 'j' | 'n' | 'J' | 'K') {
            return Err("unknown test mode".into());
        }
        if !(10..=2000).contains(&self.step) {
            return Err("step must be 10-2000 Hz".into());
        }
        if !(self.step..=10_000).contains(&self.range) {
            return Err("range must be at least one step and at most 10000 Hz".into());
        }
        if self.points() > MAX_POINTS {
            return Err(format!(
                "too many steps (limit {MAX_POINTS}): widen the step"
            ));
        }
        Ok(())
    }

    pub fn points(&self) -> u32 {
        self.range * 2 / self.step + 1
    }
}

/// The frame count and BER from MMDVMCal's end-of-call line, like
/// `DMR voice end received, total frames: 123, bits: 1, errors: 2, BER: 0.2500%`.
pub fn parse_result(line: &str) -> Option<(u32, f32)> {
    if !(line.contains("voice end received")
        || line.contains("TDU received")
        || line.contains("Transmission lost"))
    {
        return None;
    }
    let frames = number_after(line, "total frames:")?.parse().ok()?;
    let ber = number_after(line, "BER:")?.parse().ok()?;
    Some((frames, ber))
}

fn number_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = line[line.find(key)? + key.len()..].trim_start();
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

/// The modem's frequency from a line such as `Enter frequency (current: 433000000 Hz)`.
pub fn parse_freq(line: &str) -> Option<u32> {
    let i = line.find("(current")?;
    let rest = line[i + "(current".len()..].trim_start_matches([':', ' ']);
    number_after(rest, "")?.parse().ok()
}

/// The best step from the measurements, or None with too few usable points.
/// Each step's rate is averaged with its neighbours, weighted by frames, so
/// one noisy call does not decide the answer.
pub fn analyze(points: &[Point], nominal: u32) -> Option<Best> {
    let mut good: Vec<&Point> = points.iter().filter(|p| p.frames >= MIN_FRAMES).collect();
    good.sort_by_key(|p| p.freq);
    if good.len() < 3 {
        return None;
    }
    let mut best: Option<Best> = None;
    for i in 0..good.len() {
        let lo = i.saturating_sub(1);
        let hi = (i + 1).min(good.len() - 1);
        let (mut sum, mut weight) = (0.0f32, 0.0f32);
        for p in &good[lo..=hi] {
            sum += p.ber * p.frames as f32;
            weight += p.frames as f32;
        }
        let ber = sum / weight;
        let offset = i64::from(good[i].freq) - i64::from(nominal);
        let better = match &best {
            None => true,
            Some(b) => ber < b.ber || (ber == b.ber && offset.abs() < b.offset.abs()),
        };
        if better {
            best = Some(Best {
                freq: good[i].freq,
                offset,
                ber,
            });
        }
    }
    best
}

fn log(line: &str) {
    let mut s = st();
    s.log.push(line.to_string());
    if s.log.len() > LOG_LINES {
        let drop = s.log.len() - LOG_LINES;
        s.log.drain(..drop);
    }
}

fn set_phase(phase: &str, message: &str) {
    let mut s = st();
    s.phase = phase.into();
    s.message = message.into();
}

fn open_pty() -> std::io::Result<(File, OwnedFd)> {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty fills in two new descriptors that nothing else owns.
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created above.
    unsafe { Ok((File::from_raw_fd(master), OwnedFd::from_raw_fd(slave))) }
}

/// The modem port and speed the mode programs use, from the generated MMDVM-Host.ini.
fn modem_port() -> Option<(String, String)> {
    let ini = std::fs::read_to_string(dmrboot_core::ini::MMDVM_INI).ok()?;
    let get = |key: &str| {
        ini.lines()
            .find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_string()))
    };
    if get("Protocol=")? != "uart" {
        return None;
    }
    Some((get("UARTPort=")?, get("UARTSpeed=")?))
}

fn send(master: &mut File, text: &str) -> Result<(), String> {
    master
        .write_all(text.as_bytes())
        .and_then(|_| master.flush())
        .map_err(|e| format!("cannot type to MMDVMCal: {e}"))?;
    thread::sleep(Duration::from_millis(300));
    Ok(())
}

/// Starts the sweep on its own thread. Err if one is already running or the
/// settings are unusable.
pub fn start(shared: &Shared, params: Params) -> Result<(), String> {
    params.check()?;
    let nominal = shared
        .lock()
        .config
        .as_ref()
        .map(|c| c.general.rx_frequency)
        .and_then(|f| u32::try_from(f).ok())
        .filter(|f| *f >= 100_000_000)
        .ok_or("this Pi has no receive frequency in its settings")?;
    let (port, speed) = modem_port()
        .ok_or("the modem must be a UART modem with a known port (not an I2C or UDP modem)")?;
    {
        let mut s = st();
        if s.running {
            return Err("a sweep is already running".into());
        }
        *s = State {
            phase: "starting".into(),
            running: true,
            message: "Stopping the mode programs".into(),
            nominal,
            step: params.step,
            total: params.points(),
            ..State::default()
        };
    }
    let shared = shared.clone();
    thread::spawn(move || {
        let result = sweep(&shared, &params, nominal, &port, &speed);
        shared.lock().paused = false;
        let mut s = st();
        s.running = false;
        match result {
            Ok(()) => {}
            Err(e) => {
                s.phase = "error".into();
                s.message = e;
            }
        }
        drop(s);
        shared.agent_log("calibration sweep finished; restarting the modes");
    });
    Ok(())
}

fn sweep(shared: &Shared, p: &Params, nominal: u32, port: &str, speed: &str) -> Result<(), String> {
    shared.lock().paused = true;
    shared.agent_log("calibration sweep: stopping the modes");
    thread::sleep(Duration::from_secs(3));

    let (mut master, slave) = open_pty().map_err(|e| format!("no terminal: {e}"))?;
    let bin = env("DMRBOOT_MMDVMCAL", "/usr/bin/MMDVMCal");
    let mut cmd = Command::new(&bin);
    cmd.args([speed, port]);
    let slave_in = slave.try_clone().map_err(|e| e.to_string())?;
    let slave_err = slave.try_clone().map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::from(slave_err));
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| {
        format!("cannot start {bin}: {e}. This image may have been built without MMDVMCal")
    })?;
    drop(cmd);

    let mut reader = master.try_clone().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let mut buf = [0u8; 512];
        let mut line = String::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for ch in String::from_utf8_lossy(&buf[..n]).chars() {
                        if ch == '\n' || ch == '\r' {
                            let l = line.trim().to_string();
                            line.clear();
                            if !l.is_empty() && tx.send(l).is_err() {
                                return;
                            }
                        } else {
                            line.push(ch);
                        }
                    }
                }
            }
        }
    });

    let result = drive(&mut master, &rx, p, nominal);
    let _ = send(&mut master, "q");
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
        thread::sleep(Duration::from_millis(200));
    }
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn next_line(rx: &mpsc::Receiver<String>, wait: Duration) -> Option<String> {
    let l = rx.recv_timeout(wait).ok()?;
    log(&l);
    Some(l)
}

fn stopped() -> bool {
    st().stop
}

fn drive(
    master: &mut File,
    rx: &mpsc::Receiver<String>,
    p: &Params,
    nominal: u32,
) -> Result<(), String> {
    // The banner: only boards with frequency control list the frequency key.
    set_phase("starting", "Waiting for MMDVMCal to talk to the modem");
    let until = Instant::now() + Duration::from_secs(20);
    let mut found = false;
    while Instant::now() < until {
        let Some(l) = next_line(rx, Duration::from_secs(1)) else {
            continue;
        };
        if l.contains("Board not supported")
            || l.contains("Unable to read")
            || l.contains("not responding")
        {
            return Err(format!("MMDVMCal could not use the modem: {l}"));
        }
        if parse_freq(&l).is_some() {
            found = true;
            break;
        }
    }
    if !found {
        return Err(
            "this modem has no frequency control in MMDVMCal (only MMDVM_HS style boards do), \
             or it did not answer"
                .into(),
        );
    }
    thread::sleep(Duration::from_millis(500));
    while next_line(rx, Duration::from_millis(300)).is_some() {}

    let start = nominal - p.range.min(nominal);
    send(master, "E")?;
    send(master, &format!("{start}\n"))?;
    let mut ok = false;
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        match next_line(rx, Duration::from_millis(500)) {
            Some(l) if l.contains("New frequency") => {
                ok = true;
                break;
            }
            Some(l) if l.contains("Not valid") => break,
            _ => {}
        }
    }
    if !ok {
        return Err(format!("the modem would not take {start} Hz"));
    }
    send(master, "Z")?;
    send(master, &format!("{}\n", p.step))?;
    send(master, &p.mode.to_string())?;

    let total = p.points();
    let mut points: Vec<Point> = Vec::new();
    for i in 0..total {
        let freq = start + i * p.step;
        st().freq = freq;
        set_phase(
            "waiting",
            "Key your radio for 5 seconds or more, then let go",
        );
        let gave_up = Instant::now() + Duration::from_secs(15 * 60);
        loop {
            if Instant::now() > gave_up {
                return Err("no call heard for 15 minutes; sweep abandoned".into());
            }
            if stopped() {
                set_phase("stopped", "Stopped");
                st().points = points;
                return Ok(());
            }
            let Some(l) = next_line(rx, Duration::from_secs(1)) else {
                continue;
            };
            if let Some((frames, ber)) = parse_result(&l) {
                if frames < MIN_FRAMES {
                    set_phase("waiting", "That call was too short, key again");
                    continue;
                }
                points.push(Point { freq, ber, frames });
                st().points = points.clone();
                break;
            }
        }
        if i + 1 < total {
            send(master, "F")?;
        }
    }
    let best = analyze(&points, nominal);
    let mut s = st();
    s.points = points;
    match best {
        Some(b) => {
            s.message = format!("Suggested RXOffset: {:+} Hz", b.offset);
            s.best = Some(b);
        }
        None => s.message = "Not enough good calls to pick a best step".into(),
    }
    s.phase = "done".into();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_end_of_call_line() {
        let l = "DMR voice end received, total frames: 123, bits: 17343, errors: 43, BER: 0.2479%";
        assert_eq!(parse_result(l), Some((123, 0.2479)));
        assert_eq!(
            parse_result("DMR audio seq. 1, FEC BER % (errs): 0.0% (0/141)"),
            None
        );
        assert_eq!(
            parse_result(
                "Transmission lost, total frames: 40, bits: 5640, errors: 0, BER: 0.00000%"
            ),
            Some((40, 0.0))
        );
    }

    #[test]
    fn reads_the_frequency_line() {
        assert_eq!(
            parse_freq("    E/e      Enter frequency (current: 433000000 Hz)"),
            Some(433_000_000)
        );
        assert_eq!(
            parse_freq("Enter frequency (current 433000000 Hz):"),
            Some(433_000_000)
        );
        assert_eq!(parse_freq("no frequency here"), None);
    }

    #[test]
    fn picks_the_minimum_and_ignores_blips() {
        let nominal = 433_000_000;
        // BER falls to a minimum 300 Hz above nominal.
        let mut pts: Vec<Point> = (-5..=5)
            .map(|i: i64| {
                let off = i * 150;
                Point {
                    freq: (i64::from(nominal) + off) as u32,
                    ber: 0.2 + ((off - 300) as f32 / 400.0).powi(2),
                    frames: 100,
                }
            })
            .collect();
        // A short, lucky call far from the minimum must not win.
        pts.push(Point {
            freq: nominal - 1000,
            ber: 0.0,
            frames: 2,
        });
        let b = analyze(&pts, nominal).unwrap();
        assert_eq!(b.offset, 300);
        assert!(analyze(&pts[..2], nominal).is_none());
    }

    #[test]
    fn checks_the_sweep_settings() {
        let ok = Params {
            range: 1500,
            step: 150,
            mode: 'b',
        };
        assert!(ok.check().is_ok());
        assert_eq!(ok.points(), 21);
        assert!(Params {
            step: 5,
            ..ok_params()
        }
        .check()
        .is_err());
        assert!(Params {
            mode: 'x',
            ..ok_params()
        }
        .check()
        .is_err());
        assert!(Params {
            range: 10_000,
            step: 10,
            mode: 'b'
        }
        .check()
        .is_err());
    }

    /// A stand-in for MMDVMCal on a real terminal: lists the frequency key,
    /// takes E/Z lines, and prints a call result at the start and after each F,
    /// with the lowest error rate 300 Hz above the 433 MHz start.
    const FAKE: &str = r#"
import os, sys, termios, tty
fd = 0
saved = termios.tcgetattr(fd)
tty.setraw(fd)
freq = 433000000; step = 50; mode = False
def out(t): os.write(1, (t + "\r\n").encode())
def line():
    termios.tcsetattr(fd, termios.TCSANOW, saved)
    l = sys.stdin.readline()
    tty.setraw(fd)
    return l
def result():
    ber = 0.2 + ((freq - 433000300) / 400.0) ** 2
    out("DMR voice end received, total frames: 50, bits: 7050, errors: 1, BER: %.4f%%" % ber)
out("    E/e      Enter frequency (current: %d Hz)" % freq)
while True:
    c = os.read(0, 1).decode()
    if c == "E":
        freq = int(line()); out("New frequency: %d Hz" % freq)
    elif c == "Z":
        step = int(line()); out("New frequency step: %d Hz" % step)
    elif c == "b":
        mode = True; result()
    elif c == "F" and mode:
        freq += step; result()
    elif c == "q":
        break
"#;

    #[test]
    fn sweeps_a_stand_in_mmdvmcal_on_a_terminal() {
        let dir = std::env::temp_dir().join(format!("dmrboot-cal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("MMDVMCal");
        std::fs::write(
            &script,
            format!("#!/usr/bin/env python3\n{}", FAKE.trim_start()),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::env::set_var("DMRBOOT_MMDVMCAL", &script);
        let shared = Shared::new(
            crate::sys::Identity {
                serial: "9f3a21c7".into(),
                mac: String::new(),
                model: "pi4".into(),
                image_version: "dev".into(),
                boot_source: dmrboot_core::wire::BootSource::Unknown,
                boot_slot: None,
            },
            String::new(),
            String::new(),
        );
        let p = Params {
            range: 1000,
            step: 250,
            mode: 'b',
        };
        *st() = State {
            running: true,
            nominal: 433_000_300 - 300,
            ..State::default()
        };
        // nominal 433,000,000: start 432,999,000, step 250, nine points.
        sweep(&shared, &p, 433_000_000, "/dev/null", "115200").unwrap();
        let s = st().clone();
        assert_eq!(s.phase, "done", "{}", s.message);
        assert_eq!(s.points.len(), 9);
        assert_eq!(s.best.as_ref().unwrap().offset, 250);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn ok_params() -> Params {
        Params {
            range: 1500,
            step: 150,
            mode: 'b',
        }
    }
}
