//! Shows a RemoteTerm server's MeshCore messages full screen. No keyboard,
//! mouse or desktop: it draws straight to the framebuffer.

mod fb;
mod feed;
mod fetch;
mod render;

use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use dmrboot_core::model::MeshcoreConfig;
use feed::Feed;
use render::{Canvas, Fonts, Status};

const POLL: Duration = Duration::from_secs(3);
/// Redrawn now and then even when unchanged, to repair anything drawn over it.
const REFRESH: Duration = Duration::from_secs(30);

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

const USAGE: &str = "usage: meshcore-display [--config FILE.json] [--card meshcore.conf]
                        [--png OUT.png [--size 1280x720]]";

struct Args {
    config: Option<String>,
    card: String,
    png: Option<String>,
    size: (usize, usize),
}

fn args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        config: None,
        card: "/boot/meshcore.conf".into(),
        png: None,
        size: (1280, 720),
    };
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--config" => a.config = Some(value()?),
            "--card" => a.card = value()?,
            "--png" => a.png = Some(value()?),
            "--size" => {
                let v = value()?;
                let parsed = v
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .filter(|&(w, h)| (1..=7680).contains(&w) && (1..=4320).contains(&h));
                a.size = parsed.ok_or(format!("bad size {v}"))?;
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    Ok(a)
}

/// The agent's settings, with blanks filled in from the card.
fn settings(a: &Args) -> Result<MeshcoreConfig, String> {
    let mut m = match &a.config {
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
            serde_json::from_str(&text).map_err(|e| format!("{path}: {e}"))?
        }
        None => MeshcoreConfig::default(),
    };
    if let Ok(card) = std::fs::read_to_string(&a.card) {
        dmrboot_core::meshcore::fill_from_card(&mut m, &card);
    }
    Ok(m)
}

fn poll(m: &MeshcoreConfig) -> Result<Feed, String> {
    if m.url.trim().is_empty() {
        return Err("No RemoteTerm address. Set it in the boot server or in meshcore.conf.".into());
    }
    let body = fetch::get(m, &feed::path(m.show_direct, &m.timezone, m.activity_minutes)).map_err(|e| {
        if e.starts_with("invalid peer certificate") && m.fingerprint.trim().is_empty() {
            "RemoteTerm's certificate is not publicly trusted. Add its SHA-256 fingerprint in the boot server or meshcore.conf.".to_string()
        } else {
            e
        }
    })?;
    serde_json::from_slice(&body).map_err(|e| format!("unexpected answer from RemoteTerm: {e}"))
}

fn draw(c: &mut Canvas, last: Option<&Feed>, error: Option<&str>) {
    match (last, error) {
        (Some(feed), None) => {
            let status = Status {
                text: if feed.radio_connected {
                    "RemoteTerm connected"
                } else {
                    "Radio disconnected"
                },
                ok: feed.radio_connected,
                clock: &feed.time,
            };
            render::draw_feed(c, feed, &status);
        }
        // Keep the last messages up, but do not show a stopped clock.
        (Some(feed), Some(_)) => {
            let status = Status {
                text: "RemoteTerm unreachable, showing older messages",
                ok: false,
                clock: "--:--",
            };
            render::draw_feed(c, feed, &status);
        }
        (None, error) => {
            render::draw_waiting(c, "Waiting for RemoteTerm", error.unwrap_or("Connecting…"))
        }
    }
}

fn write_png(path: &str, c: &Canvas) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(
        std::io::BufWriter::new(file),
        c.width as u32,
        c.height as u32,
    );
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&c.pixels))
        .map_err(|e| e.to_string())
}

fn run(a: Args) -> Result<(), String> {
    let fonts = Fonts::load();
    if let Some(out) = &a.png {
        let config = settings(&a);
        let answer = config.as_ref().map_err(Clone::clone).and_then(poll);
        let mut c = Canvas::new(a.size.0, a.size.1, &fonts);
        if let Ok(m) = &config {
            c.set_text_size(&m.text_size);
        }
        draw(
            &mut c,
            answer.as_ref().ok(),
            answer.as_ref().err().map(String::as_str),
        );
        write_png(out, &c)?;
        return answer.map(|_| ());
    }

    // SAFETY: the handler only stores to an atomic.
    unsafe {
        let handler = stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
    let screen = fb::Screen::open("/dev/fb0", "/dev/tty1").map_err(|e| format!("screen: {e}"))?;
    let mut last: Option<Feed> = None;
    let mut error: Option<String> = None;
    let mut shown: Vec<u8> = Vec::new();
    let mut shown_at = Instant::now();
    while !STOP.load(Ordering::Relaxed) {
        let mut c = Canvas::new(screen.width, screen.height, &fonts);
        let config = settings(&a);
        if let Ok(m) = &config {
            c.set_text_size(&m.text_size);
        }
        match config.and_then(|m| poll(&m)) {
            Ok(feed) => {
                if error.take().is_some() {
                    println!("connected to RemoteTerm");
                }
                last = Some(feed);
            }
            Err(e) => {
                if error.as_ref() != Some(&e) {
                    println!("{e}");
                    error = Some(e);
                }
            }
        }
        draw(&mut c, last.as_ref(), error.as_deref());
        if c.pixels != shown || shown_at.elapsed() >= REFRESH {
            screen.show(&c.pixels).map_err(|e| format!("screen: {e}"))?;
            shown = c.pixels;
            shown_at = Instant::now();
        }
        thread::sleep(POLL);
    }
    Ok(())
}

fn main() -> ExitCode {
    match args(std::env::args().skip(1)) {
        Ok(a) => match run(a) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}
