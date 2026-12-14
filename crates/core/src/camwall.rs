//! The camera wall role: RTSP cameras on the HDMI screen, drawn by
//! [viewpie](https://github.com/snoack/viewpie).
//!
//! The admin page stores the wall in a few short text fields; [`yaml`] turns
//! them into the `viewpie.yaml` the program reads. The checks mirror
//! viewpie's own, so a mistake shows on the device page instead of as a black
//! screen.

use crate::model::DeviceConfig;
use serde::{Deserialize, Serialize};

/// Wi-Fi settings on a camera wall's SD card (read by the network script).
pub const CARD_FILE: &str = "wifi.conf";

/// A vc4 has sixteen overlay planes, shared by both screens.
const MAX_TILES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CameraWallConfig {
    /// One camera per line: `name url [fullscreen_url]`.
    pub cameras: String,
    pub screen1: WallScreen,
    /// Used only when it has tiles.
    pub screen2: WallScreen,
    /// Seconds a tile shows each of its cameras.
    pub rotation_interval: u32,
    /// Pixels between tiles.
    pub spacing: u32,
    /// `#rrggbb`.
    pub background: String,
    /// Disconnect the cameras while the TV is off or on another input.
    pub pause_off_screen: bool,
    /// A complete viewpie.yaml that replaces everything above.
    pub custom_yaml: String,
    /// `salt$hash` of the password for the camera page on the Pi itself;
    /// empty = that page is off. See [`hash_password`].
    pub page_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct WallScreen {
    /// `HDMI-A-1`; empty = the connected one.
    pub connector: String,
    /// `1920x1080` or `1920x1080@60`; empty = the screen's own.
    pub mode: String,
    /// viewpie's grid picture; empty = smallest square grid.
    pub layout: String,
    /// One tile per line: `[slot:] camera[, camera] [@seconds]`.
    pub tiles: String,
}

impl Default for CameraWallConfig {
    fn default() -> Self {
        CameraWallConfig {
            cameras: String::new(),
            screen1: WallScreen::default(),
            screen2: WallScreen::default(),
            rotation_interval: 8,
            spacing: 0,
            background: "#000000".into(),
            pause_off_screen: false,
            custom_yaml: String::new(),
            page_password: String::new(),
        }
    }
}

/// Slows down guessing from a copied SD card.
const ROUNDS: u32 = 100_000;

/// `salt$hash` for [`CameraWallConfig::page_password`].
pub fn hash_password(salt: &str, password: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut sum = Sha256::digest(format!("{salt}${password}").as_bytes());
    for _ in 1..ROUNDS {
        sum = Sha256::digest(sum);
    }
    let hex: String = sum.iter().map(|b| format!("{b:02x}")).collect();
    format!("{salt}${hex}")
}

pub fn password_matches(stored: &str, password: &str) -> bool {
    stored
        .split_once('$')
        .is_some_and(|(salt, _)| hash_password(salt, password) == stored)
}

struct Camera<'a> {
    name: &'a str,
    url: &'a str,
    full: Option<&'a str>,
}

struct Tile<'a> {
    slot: Option<&'a str>,
    cameras: Vec<&'a str>,
    seconds: Option<u32>,
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

fn is_rtsp(url: &str) -> bool {
    url.starts_with("rtsp://") || url.starts_with("rtsps://")
}

fn cameras<'a>(text: &'a str, errors: &mut Vec<String>) -> Vec<Camera<'a>> {
    let mut out: Vec<Camera> = Vec::new();
    for (n, line) in lines(text).enumerate() {
        let mut words = line.split_whitespace();
        let name = words.next().unwrap_or_default();
        let (url, full, extra) = (words.next(), words.next(), words.next());
        // Messages name the line, never the URL: it can hold a password.
        let at = format!("Camera line {}", n + 1);
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            errors.push(format!(
                "{at}: start with a short name (letters, digits, - or _), then the address"
            ));
        } else if out.iter().any(|c| c.name == name) {
            errors.push(format!("{at}: the name {name} is used twice"));
        } else if extra.is_some() {
            errors.push(format!(
                "{at}: only a name, an address and a fullscreen address"
            ));
        } else if !url.is_some_and(is_rtsp) || full.is_some_and(|f| !is_rtsp(f)) {
            errors.push(format!(
                "{at}: {name} needs an address starting rtsp:// or rtsps://"
            ));
        } else {
            out.push(Camera {
                name,
                url: url.unwrap_or_default(),
                full,
            });
        }
    }
    out
}

fn tiles<'a>(text: &'a str, screen: usize, errors: &mut Vec<String>) -> Vec<Tile<'a>> {
    let mut out = Vec::new();
    for (n, line) in lines(text).enumerate() {
        let (slot, rest) = match line.split_once(':') {
            Some((s, r)) => (Some(s.trim()), r),
            None => (None, line),
        };
        let mut cameras = Vec::new();
        let mut seconds = None;
        for word in rest
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|w| !w.is_empty())
        {
            if let Some(s) = word.strip_prefix('@') {
                match s.parse::<u32>() {
                    Ok(v) if v >= 1 => seconds = Some(v),
                    _ => errors.push(format!(
                        "Screen {screen} tile {}: @ takes whole seconds, like @20",
                        n + 1
                    )),
                }
            } else if cameras.contains(&word) {
                errors.push(format!(
                    "Screen {screen} tile {}: {word} is named twice",
                    n + 1
                ));
            } else {
                cameras.push(word);
            }
        }
        out.push(Tile {
            slot,
            cameras,
            seconds,
        });
    }
    out
}

/// The slot names of a layout picture, or what is wrong with it: a square
/// grid where each name covers one solid square block and `.` is empty.
fn layout_slots(text: &str) -> Result<Vec<&str>, String> {
    let rows: Vec<Vec<&str>> = lines(text)
        .map(|l| l.split_whitespace().collect())
        .collect();
    if rows.iter().any(|r| r.len() != rows.len()) {
        return Err(
            "the layout must be square: as many rows as there are names in each row".into(),
        );
    }
    let mut names: Vec<&str> = Vec::new();
    for name in rows.iter().flatten() {
        if *name != "." && !names.contains(name) {
            names.push(name);
        }
    }
    for name in &names {
        let cells: Vec<(usize, usize)> = rows
            .iter()
            .enumerate()
            .flat_map(|(r, row)| {
                row.iter()
                    .enumerate()
                    .filter(|(_, c)| *c == name)
                    .map(move |(c, _)| (r, c))
            })
            .collect();
        let span = |v: Vec<usize>| v.iter().max().unwrap_or(&0) - v.iter().min().unwrap_or(&0) + 1;
        let h = span(cells.iter().map(|c| c.0).collect());
        let w = span(cells.iter().map(|c| c.1).collect());
        if w != h || cells.len() != w * h {
            return Err(format!("slot {name} must cover one solid square block"));
        }
    }
    Ok(names)
}

fn mode_ok(mode: &str) -> bool {
    let (size, rate) = match mode.split_once('@') {
        Some((s, r)) => (s, Some(r)),
        None => (mode, None),
    };
    let number = |s: &str| s.parse::<u32>().is_ok();
    size.split_once('x')
        .is_some_and(|(w, h)| number(w) && number(h))
        && rate.is_none_or(number)
}

/// A YAML double-quoted string (JSON's quoting is valid YAML).
fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

/// The `viewpie.yaml` for this wall, or everything that is wrong with it.
/// A custom file is passed through as written; viewpie checks it on the Pi.
pub fn yaml(c: &CameraWallConfig) -> Result<String, Vec<String>> {
    if !c.custom_yaml.trim().is_empty() {
        return Ok(format!("{}\n", c.custom_yaml.replace('\r', "").trim_end()));
    }
    let mut errors = Vec::new();
    let cams = cameras(&c.cameras, &mut errors);
    if lines(&c.cameras).next().is_none() {
        errors.push("Add at least one camera".into());
    }
    let background = c.background.trim();
    if !(background.len() == 7
        && background.starts_with('#')
        && background[1..].chars().all(|d| d.is_ascii_hexdigit()))
    {
        errors.push("The background colour must look like #000000".into());
    }
    if c.rotation_interval < 1 {
        errors.push("Seconds per camera must be 1 or more".into());
    }

    let two = lines(&c.screen2.tiles).next().is_some();
    let screens: &[&WallScreen] = if two {
        &[&c.screen1, &c.screen2]
    } else {
        &[&c.screen1]
    };
    if two {
        let (a, b) = (c.screen1.connector.trim(), c.screen2.connector.trim());
        if a.is_empty() || b.is_empty() || a == b {
            errors.push("With two screens, name a different connector for each".into());
        }
    }

    let mut out = format!(
        "rotation_interval: {}\nspacing: {}\nbackground: {}\npause_off_screen: {}\nfeeds:\n",
        c.rotation_interval,
        c.spacing,
        quote(background),
        c.pause_off_screen
    );
    for cam in &cams {
        match cam.full {
            Some(full) => out.push_str(&format!(
                "  {}:\n    url: {}\n    fullscreen_url: {}\n",
                quote(cam.name),
                quote(cam.url),
                quote(full)
            )),
            None => out.push_str(&format!("  {}: {}\n", quote(cam.name), quote(cam.url))),
        }
    }
    out.push_str("displays:\n");

    let mut shown: Vec<&str> = Vec::new();
    let mut total = 0;
    for (i, screen) in screens.iter().enumerate() {
        let n = i + 1;
        let mut list = tiles(&screen.tiles, n, &mut errors);
        let has_layout = lines(&screen.layout).next().is_some();
        if list.is_empty() {
            if has_layout {
                errors.push(format!(
                    "Screen {n}: a layout needs a tile line for each of its slots"
                ));
            }
            list = cams
                .iter()
                .map(|cam| Tile {
                    slot: None,
                    cameras: vec![cam.name],
                    seconds: None,
                })
                .collect();
        }
        total += list.len();

        let slots = match has_layout.then(|| layout_slots(&screen.layout)) {
            Some(Ok(s)) => s,
            Some(Err(e)) => {
                errors.push(format!("Screen {n}: {e}"));
                Vec::new()
            }
            None => Vec::new(),
        };
        let mut filled: Vec<&str> = Vec::new();
        for (t, tile) in list.iter().enumerate() {
            let at = format!("Screen {n} tile {}", t + 1);
            if tile.cameras.is_empty() {
                errors.push(format!("{at}: name a camera"));
            }
            for name in &tile.cameras {
                if !cams.iter().any(|cam| cam.name == *name) {
                    errors.push(format!("{at}: there is no camera called {name}"));
                }
                shown.push(name);
            }
            match tile.slot {
                Some(s) if !has_layout => errors.push(format!(
                    "{at}: the slot {s} only means something with a layout"
                )),
                Some(s) if !slots.contains(&s) => {
                    errors.push(format!("{at}: the layout has no slot {s}"))
                }
                Some(s) if filled.contains(&s) => {
                    errors.push(format!("{at}: slot {s} is filled twice"))
                }
                Some(s) => filled.push(s),
                None if has_layout => {
                    errors.push(format!("{at}: start the line with its slot, like a: porch"))
                }
                None => {}
            }
        }
        for s in &slots {
            if !filled.contains(s) {
                errors.push(format!("Screen {n}: no tile fills slot {s}"));
            }
        }

        let mut first = true;
        let mut key = |out: &mut String, text: String| {
            out.push_str(if first { "  - " } else { "    " });
            first = false;
            out.push_str(&text);
            out.push('\n');
        };
        if !screen.connector.trim().is_empty() {
            key(
                &mut out,
                format!("connector: {}", quote(screen.connector.trim())),
            );
        }
        let mode = screen.mode.trim();
        if !mode.is_empty() {
            if !mode_ok(mode) {
                errors.push(format!(
                    "Screen {n}: the mode must look like 1920x1080 or 1920x1080@60"
                ));
            }
            key(&mut out, format!("mode: {}", quote(mode)));
        }
        if has_layout {
            key(&mut out, "layout: |".into());
            for row in lines(&screen.layout) {
                out.push_str(&format!("      {row}\n"));
            }
        }
        key(&mut out, "viewports:".into());
        for tile in &list {
            let names: Vec<String> = tile.cameras.iter().map(|s| quote(s)).collect();
            let mut fields = Vec::new();
            if let Some(s) = tile.slot {
                fields.push(format!("slot: {}", quote(s)));
            }
            fields.push(format!("feeds: [{}]", names.join(", ")));
            if let Some(s) = tile.seconds {
                fields.push(format!("rotation_interval: {s}"));
            }
            out.push_str(&format!("      - {{{}}}\n", fields.join(", ")));
        }
    }
    for cam in &cams {
        if !shown.contains(&cam.name) {
            errors.push(format!("No tile shows the camera {}", cam.name));
        }
    }
    if total > MAX_TILES {
        errors.push(format!("At most {MAX_TILES} tiles across both screens"));
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// The wall without anything secret: camera addresses keep only their host
/// (a login or an access token can be anywhere else in them).
pub fn redact(c: &CameraWallConfig) -> CameraWallConfig {
    let hide = |word: &str| match word.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split(['/', '?']).next().unwrap_or_default();
            let host = authority.rsplit('@').next().unwrap_or_default();
            format!("{scheme}://{host}/hidden")
        }
        None => word.to_string(),
    };
    let cameras = c
        .cameras
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(hide)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n");
    CameraWallConfig {
        cameras,
        custom_yaml: if c.custom_yaml.trim().is_empty() {
            String::new()
        } else {
            "# hidden\n".into()
        },
        ..c.clone()
    }
}

/// The file written onto a new card so a Pi on Wi-Fi can get online.
pub fn card_file(config: Option<&DeviceConfig>) -> String {
    let default = DeviceConfig::default();
    let n = &config.unwrap_or(&default).network;
    let one = |s: &str| s.replace(['\r', '\n'], "");
    format!(
        "# Wi-Fi for this camera wall. Leave WIFI_SSID empty on a Pi with a network cable.\n\
         WIFI_SSID={}\n\
         WIFI_PSK={}\n\
         WIFI_COUNTRY={}\n",
        one(&n.wifi_ssid),
        one(&n.wifi_psk),
        if n.wifi_country.is_empty() {
            "US".to_string()
        } else {
            one(&n.wifi_country)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(cameras: &str, layout: &str, tiles: &str) -> CameraWallConfig {
        CameraWallConfig {
            cameras: cameras.into(),
            screen1: WallScreen {
                layout: layout.into(),
                tiles: tiles.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn cameras_alone_fill_a_grid() {
        let y = yaml(&wall(
            "porch rtsp://u:p@192.0.2.1/a\nyard rtsps://192.0.2.2/b rtsp://192.0.2.2/hd",
            "",
            "",
        ))
        .unwrap();
        assert!(
            y.contains("  \"porch\": \"rtsp://u:p@192.0.2.1/a\"\n"),
            "{y}"
        );
        assert!(y.contains("fullscreen_url: \"rtsp://192.0.2.2/hd\""), "{y}");
        assert!(
            y.contains("  - viewports:\n      - {feeds: [\"porch\"]}\n"),
            "{y}"
        );
    }

    #[test]
    fn layout_and_tiles() {
        let y = yaml(&wall(
            "a rtsp://h/a\nb rtsp://h/b\nc rtsp://h/c",
            "x x y\nx x .\n. . .",
            "x: a\ny: b, c @20",
        ))
        .unwrap();
        assert!(y.contains("layout: |\n      x x y\n"), "{y}");
        assert!(y.contains("{slot: \"y\", feeds: [\"b\", \"c\"], rotation_interval: 20}"));
    }

    #[test]
    fn mistakes_are_named_without_addresses() {
        let e = yaml(&wall(
            "a rtsp://u:secret@h/a\nb http://u:secret@h/b\nc rtsp://h/c",
            "x y\nx y",
            "x: a",
        ))
        .unwrap_err()
        .join("; ");
        assert!(e.contains("b needs an address"), "{e}");
        assert!(e.contains("slot x must cover"), "{e}");
        assert!(e.contains("No tile shows the camera c"), "{e}");
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn two_screens_need_connectors() {
        let mut c = wall("a rtsp://h/a", "", "");
        c.screen2.tiles = "a".into();
        assert!(yaml(&c).is_err());
        c.screen1.connector = "HDMI-A-1".into();
        c.screen2.connector = "HDMI-A-2".into();
        assert!(yaml(&c).unwrap().contains("  - connector: \"HDMI-A-2\"\n"));
    }

    #[test]
    fn redaction_keeps_only_the_host() {
        let mut c = wall("a rtsps://u:pw@192.0.2.1:7441/tok3n?x=1", "", "");
        c.custom_yaml = "feeds: {a: rtsp://u:pw@h}".into();
        let r = redact(&c);
        assert_eq!(r.cameras, "a rtsps://192.0.2.1:7441/hidden");
        assert!(!r.custom_yaml.contains("pw"));
    }
}
