//! Draws the screen: a header, a colour key of the channels on the left, the
//! latest messages as cards and the senders heard recently on the right. Everything is laid out on a 1280x720 design and
//! scaled to the real screen.

use fontdue::{Font, FontSettings};

use crate::feed::{Feed, Message};

type Rgb = [u8; 3];

const BG: Rgb = [0x0D, 0x11, 0x17];
const BAR: Rgb = [0x13, 0x19, 0x23];
const PANEL: Rgb = [0x10, 0x15, 0x1D];
const CARD: Rgb = [0x16, 0x1D, 0x28];
const BORDER: Rgb = [0x2A, 0x32, 0x40];
const FG: Rgb = [0xE6, 0xED, 0xF3];
const MUTED: Rgb = [0x9A, 0xA7, 0xB8];
const OK: Rgb = [0x4A, 0xDE, 0x80];
const WARN: Rgb = [0xFB, 0xBF, 0x24];

/// Channel colours: Public and direct messages have their own, the rest take
/// one from this list by name, so a channel keeps its colour.
const PUBLIC: Rgb = [0x7C, 0xC4, 0xFF];
const DIRECT: Rgb = [0x5E, 0xEA, 0xD4];
const OTHERS: [Rgb; 6] = [
    [0xFB, 0xBF, 0x24],
    [0xC4, 0xA7, 0xFF],
    [0xFB, 0x92, 0x9B],
    [0x86, 0xEF, 0xAC],
    [0xF9, 0xA8, 0xD4],
    [0xFD, 0xBA, 0x74],
];

const BAR_H: f32 = 64.0;
const NAV_W: f32 = 232.0;
const SIDE_W: f32 = 248.0;
const GAP: f32 = 8.0;

#[derive(Clone, Copy)]
enum Face {
    Light,
    Regular,
    SemiBold,
    Mono,
}

pub struct Fonts {
    faces: [Font; 4],
    /// For symbols, scripts and emoji the main fonts lack.
    fallbacks: [Font; 2],
}

impl Fonts {
    pub fn load() -> Fonts {
        let f =
            |b: &'static [u8]| Font::from_bytes(b, FontSettings::default()).expect("built-in font");
        Fonts {
            faces: [
                f(include_bytes!("../fonts/Sora-Light.ttf")),
                f(include_bytes!("../fonts/Sora-Regular.ttf")),
                f(include_bytes!("../fonts/Sora-SemiBold.ttf")),
                f(include_bytes!("../fonts/IBMPlexMono-Regular.ttf")),
            ],
            fallbacks: [
                f(include_bytes!("../fonts/DejaVuSans.ttf")),
                f(include_bytes!("../fonts/NotoEmoji.ttf")),
            ],
        }
    }

    /// The font that has `c`; `None` if none does, and it is left out.
    fn font(&self, face: Face, c: char) -> Option<&Font> {
        std::iter::once(&self.faces[face as usize])
            .chain(&self.fallbacks)
            .find(|f| f.lookup_glyph_index(c) != 0)
    }

    /// `text` without what cannot be drawn (and the gaps that would leave).
    pub fn clean(&self, text: &str) -> String {
        let kept: String = text
            .chars()
            .filter(|&c| c.is_whitespace() || self.font(Face::Regular, c).is_some())
            .collect();
        kept.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

/// An RGB picture, three bytes per pixel.
pub struct Canvas<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
    fonts: &'a Fonts,
    /// Screen pixels per design unit.
    scale: f32,
    /// How large the message cards are drawn, 1.0 = normal.
    text_scale: f32,
}

impl<'a> Canvas<'a> {
    pub fn new(width: usize, height: usize, fonts: &'a Fonts) -> Self {
        let scale = (width as f32 / 1280.0).min(height as f32 / 720.0);
        let mut c = Canvas {
            width,
            height,
            pixels: vec![0; width * height * 3],
            fonts,
            scale,
            text_scale: 1.0,
        };
        c.pixels.as_chunks_mut::<3>().0.fill(BG);
        c
    }

    /// `normal`, `small` or `smaller`: how large the message cards are.
    pub fn set_text_size(&mut self, name: &str) {
        self.text_scale = match name.trim() {
            "small" => 0.85,
            "smaller" => 0.72,
            _ => 1.0,
        };
    }

    fn design_size(&self) -> (f32, f32) {
        (
            self.width as f32 / self.scale,
            self.height as f32 / self.scale,
        )
    }

    fn blend(&mut self, x: i32, y: i32, color: Rgb, alpha: u8) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = (y as usize * self.width + x as usize) * 3;
        let a = u32::from(alpha);
        for (p, c) in self.pixels[i..i + 3].iter_mut().zip(color) {
            *p = ((u32::from(c) * a + u32::from(*p) * (255 - a) + 127) / 255) as u8;
        }
    }

    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
        let s = self.scale;
        let (x0, y0) = ((x * s).round() as i32, (y * s).round() as i32);
        // Hairlines stay at least one pixel on small screens.
        let x1 = (((x + w) * s).round() as i32).max(x0 + 1);
        let y1 = (((y + h) * s).round() as i32).max(y0 + 1);
        for py in y0..y1 {
            for px in x0..x1 {
                self.blend(px, py, color, 255);
            }
        }
    }

    /// A filled rectangle with rounded corners of radius `r`.
    fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgb) {
        let s = self.scale;
        let (x0, y0, x1, y1) = (x * s, y * s, (x + w) * s, (y + h) * s);
        let r = (r * s).min((x1 - x0) / 2.0).min((y1 - y0) / 2.0);
        for py in y0.floor() as i32..y1.ceil() as i32 {
            for px in x0.floor() as i32..x1.ceil() as i32 {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                // How far inside the corner circle this pixel is, if in a corner.
                let cx = fx.clamp(x0 + r, x1 - r);
                let cy = fy.clamp(y0 + r, y1 - r);
                let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                let edge_x = (fx - x0).min(x1 - fx).clamp(0.0, 1.0);
                let edge_y = (fy - y0).min(y1 - fy).clamp(0.0, 1.0);
                let cover = (r - d + 0.5).clamp(0.0, 1.0).min(edge_x).min(edge_y);
                if cover > 0.0 {
                    self.blend(px, py, color, (cover * 255.0) as u8);
                }
            }
        }
    }

    fn dot(&mut self, cx: f32, cy: f32, r: f32, color: Rgb) {
        let (cx, cy, r) = (cx * self.scale, cy * self.scale, r * self.scale);
        for py in (cy - r).floor() as i32..=(cy + r).ceil() as i32 {
            for px in (cx - r).floor() as i32..=(cx + r).ceil() as i32 {
                let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
                let cover = (r - d + 0.5).clamp(0.0, 1.0);
                self.blend(px, py, color, (cover * 255.0) as u8);
            }
        }
    }

    /// Width of `text` in design units.
    fn measure(&self, face: Face, size: f32, text: &str) -> f32 {
        let px = size * self.scale;
        text.chars()
            .filter_map(|c| Some(self.fonts.font(face, c)?.metrics(c, px).advance_width))
            .sum::<f32>()
            / self.scale
    }

    /// Draws one line with its baseline at `y`; returns where it ended.
    fn text(&mut self, face: Face, size: f32, x: f32, y: f32, color: Rgb, text: &str) -> f32 {
        let px = size * self.scale;
        let mut pen = x * self.scale;
        let base = (y * self.scale).round() as i32;
        let fonts = self.fonts;
        for c in text.chars() {
            let Some(font) = fonts.font(face, c) else {
                continue;
            };
            let (m, bitmap) = font.rasterize(c, px);
            let left = pen.round() as i32 + m.xmin;
            let top = base - m.ymin - m.height as i32;
            for row in 0..m.height {
                for col in 0..m.width {
                    let a = bitmap[row * m.width + col];
                    if a != 0 {
                        self.blend(left + col as i32, top + row as i32, color, a);
                    }
                }
            }
            pen += m.advance_width;
        }
        pen / self.scale
    }

    /// `text`, shortened with an ellipsis to fit `width`.
    fn fit(&self, face: Face, size: f32, width: f32, text: &str) -> String {
        if self.measure(face, size, text) <= width {
            return text.to_string();
        }
        let room = width - self.measure(face, size, "…");
        let mut used = 0.0;
        let mut out = String::new();
        for c in text.chars() {
            used += self.measure(face, size, c.encode_utf8(&mut [0; 4]));
            if used > room {
                break;
            }
            out.push(c);
        }
        format!("{}…", out.trim_end())
    }

    /// At most `max` lines, the last one ending in an ellipsis if cut.
    fn wrap(&self, face: Face, size: f32, width: f32, max: usize, text: &str) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut words = text.split_whitespace().peekable();
        while lines.len() + 1 < max {
            let mut line = String::new();
            while let Some(word) = words.peek() {
                let longer = if line.is_empty() {
                    (*word).to_string()
                } else {
                    format!("{line} {word}")
                };
                if self.measure(face, size, &longer) > width {
                    break;
                }
                line = longer;
                words.next();
            }
            // A word wider than the column is left for the last line to cut.
            if line.is_empty() {
                break;
            }
            lines.push(line);
        }
        let rest = words.collect::<Vec<_>>().join(" ");
        if !rest.is_empty() {
            lines.push(self.fit(face, size, width, &rest));
        }
        lines
    }
}

/// What the header says about the connection.
pub struct Status<'a> {
    pub text: &'a str,
    pub ok: bool,
    pub clock: &'a str,
}

/// The colour a channel is drawn in.
fn channel_color(name: &str) -> Rgb {
    match name.trim().to_ascii_lowercase().as_str() {
        "public" => PUBLIC,
        "direct" => DIRECT,
        n => {
            // FNV-1a: the same name gives the same colour on every start.
            let hash = n.bytes().fold(0x811C_9DC5_u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
            });
            OTHERS[hash as usize % OTHERS.len()]
        }
    }
}

fn header(c: &mut Canvas, status: &Status) {
    let (w, _) = c.design_size();
    c.rect(0.0, 0.0, w, BAR_H, BAR);
    c.rect(0.0, BAR_H - 1.0, w, 1.0, BORDER);
    let title = c.text(Face::SemiBold, 22.0, 24.0, 40.0, FG, "MeshCore Live");
    let clock_w = c.measure(Face::Mono, 22.0, status.clock);
    c.text(Face::Mono, 22.0, w - 24.0 - clock_w, 41.0, FG, status.clock);
    if status.text.is_empty() {
        return;
    }
    let right = w - 24.0 - clock_w - 16.0;
    let room = right - title - 40.0 - 18.0;
    let text = c.fit(Face::Regular, 15.0, room, status.text);
    let text_w = c.measure(Face::Regular, 15.0, &text);
    let x = right - text_w;
    c.text(
        Face::Regular,
        15.0,
        x,
        37.0,
        if status.ok { FG } else { WARN },
        &text,
    );
    c.dot(x - 13.0, 32.0, 5.0, if status.ok { OK } else { WARN });
}

/// "Last 15 minutes", "Last hour", "Last 8 hours".
fn window_label(minutes: u32) -> String {
    match minutes {
        60 => "Last hour".to_string(),
        m if m > 60 && m % 60 == 0 => format!("Last {} hours", m / 60),
        m => format!("Last {m} minutes"),
    }
}

/// The channel colour key on the left, with how many messages each had lately.
fn channel_key(c: &mut Canvas, feed: &Feed) {
    let (_, h) = c.design_size();
    c.rect(0.0, BAR_H, NAV_W, h - BAR_H, PANEL);
    c.rect(NAV_W - 1.0, BAR_H, 1.0, h - BAR_H, BORDER);
    c.text(
        Face::SemiBold,
        13.0,
        24.0,
        BAR_H + 34.0,
        MUTED,
        &window_label(feed.window_minutes.unwrap_or(15)),
    );
    let mut y = BAR_H + 52.0;
    for a in &feed.activity {
        if y + 48.0 > h {
            break;
        }
        let color = channel_color(&a.channel);
        c.rrect(24.0, y + 12.0, 8.0, 24.0, 4.0, color);
        let count = a.count.to_string();
        let count_w = c.measure(Face::Mono, 14.0, &count);
        let name = c.fit(
            Face::Regular,
            16.0,
            NAV_W - 24.0 - 44.0 - count_w - 12.0,
            &c.fonts.clean(&a.channel),
        );
        c.text(Face::Regular, 16.0, 44.0, y + 30.0, FG, &name);
        c.text(
            Face::Mono,
            14.0,
            NAV_W - 24.0 - count_w,
            y + 29.0,
            MUTED,
            &count,
        );
        y += 52.0;
    }
}

/// One message as a card; the sender is in the colour of its channel. `t` is
/// the text scale; fonts stop shrinking where they would stop being readable.
fn card(c: &mut Canvas, m: &Message, lines: &[String], at: (f32, f32, f32, f32), t: f32) {
    let (x, top, width, height) = at;
    let (pad, line) = (16.0 * t, 26.0 * t);
    let (meta_px, name_px, chan_px) = (
        (13.0 * t).max(11.0),
        (17.0 * t).max(13.0),
        (14.0 * t).max(11.0),
    );
    c.rrect(x, top, width, height, 10.0 * t, CARD);
    let inner = width - 2.0 * pad;
    let mut meta = m.time.clone();
    if !m.path.is_empty() {
        meta.push_str(" · ");
        meta.push_str(&m.path);
    }
    let meta_w = c.measure(Face::Mono, meta_px, &meta);
    c.text(
        Face::Mono,
        meta_px,
        x + width - pad - meta_w,
        top + 26.0 * t,
        MUTED,
        &meta,
    );

    let room = inner - meta_w - pad;
    let sender = c.fit(
        Face::SemiBold,
        name_px,
        room * 0.6,
        &c.fonts.clean(&m.sender),
    );
    let after = c.text(
        Face::SemiBold,
        name_px,
        x + pad,
        top + 27.0 * t,
        channel_color(&m.channel),
        &sender,
    );
    let channel = c.fit(
        Face::Regular,
        chan_px,
        x + pad + room - after - 12.0,
        &c.fonts.clean(&m.channel),
    );
    c.text(
        Face::Regular,
        chan_px,
        after + 12.0,
        top + 27.0 * t,
        MUTED,
        &channel,
    );
    for (i, text) in lines.iter().enumerate() {
        c.text(
            Face::Regular,
            text_px(t),
            x + pad,
            top + 56.0 * t + i as f32 * line,
            FG,
            text,
        );
    }
}

/// The message font size at text scale `t`.
fn text_px(t: f32) -> f32 {
    (19.0 * t).max(14.0)
}

fn heard(c: &mut Canvas, feed: &Feed) {
    let (w, h) = c.design_size();
    let left = w - SIDE_W;
    c.rect(left, BAR_H, SIDE_W, h - BAR_H, PANEL);
    c.rect(left, BAR_H, 1.0, h - BAR_H, BORDER);
    let x = left + 20.0;
    c.text(
        Face::SemiBold,
        15.0,
        x,
        BAR_H + 34.0,
        MUTED,
        "Heard recently",
    );
    let mut y = BAR_H + 66.0;
    for name in &feed.heard {
        if y > h - 16.0 {
            break;
        }
        let name = c.fit(Face::SemiBold, 16.0, SIDE_W - 40.0, &c.fonts.clean(name));
        c.text(Face::SemiBold, 16.0, x, y, FG, &name);
        y += 32.0;
    }
}

/// The normal screen: the newest message at the bottom, older ones above it
/// for as long as they fit.
pub fn draw_feed(c: &mut Canvas, feed: &Feed, status: &Status) {
    let (w, h) = c.design_size();
    header(c, status);
    channel_key(c, feed);
    heard(c, feed);

    let x = NAV_W + 24.0;
    let width = (w - SIDE_W - 24.0 - x).max(80.0);
    let top = BAR_H + 16.0;
    let bottom = h - 16.0;
    let t = c.text_scale;
    let mut cards: Vec<(&Message, Vec<String>, f32)> = Vec::new();
    let mut used = 0.0;
    for m in feed.messages.iter().rev() {
        let lines = c.wrap(
            Face::Regular,
            text_px(t),
            width - 32.0 * t,
            2,
            &c.fonts.clean(&m.text),
        );
        let height = (46.0 + 26.0 * lines.len().max(1) as f32) * t;
        let next = used + height + if cards.is_empty() { 0.0 } else { GAP * t };
        if next > bottom - top && !cards.is_empty() {
            break;
        }
        used = next;
        cards.push((m, lines, height));
    }
    let mut y = bottom - used;
    for (m, lines, height) in cards.iter().rev() {
        card(c, m, lines, (x, y, width, *height), t);
        y += height + GAP * t;
    }
    if cards.is_empty() {
        c.text(Face::Regular, 24.0, x, top + 32.0, MUTED, "No messages yet");
    }
}

/// Before the first answer: what is being waited for.
pub fn draw_waiting(c: &mut Canvas, title: &str, detail: &str) {
    let (w, h) = c.design_size();
    header(
        c,
        &Status {
            text: "",
            ok: false,
            clock: "",
        },
    );
    c.text(Face::Light, 36.0, 48.0, h / 2.0 - 20.0, FG, title);
    for (i, line) in c
        .wrap(Face::Regular, 20.0, w - 96.0, 3, detail)
        .iter()
        .enumerate()
    {
        let y = h / 2.0 + 24.0 + i as f32 * 30.0;
        c.text(Face::Regular, 20.0, 48.0, y, MUTED, line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_wrapped_and_cut() {
        let fonts = Fonts::load();
        let c = Canvas::new(1280, 720, &fonts);
        let text = "word ".repeat(100) + &"x".repeat(500);
        for t in [text.as_str(), &"y".repeat(500), "short"] {
            let lines = c.wrap(Face::Regular, 24.0, 600.0, 2, t);
            assert!((1..=2).contains(&lines.len()));
            for l in &lines {
                assert!(c.measure(Face::Regular, 24.0, l) <= 600.5, "{l}");
            }
        }
    }

    #[test]
    fn window_labels() {
        assert_eq!(window_label(15), "Last 15 minutes");
        assert_eq!(window_label(60), "Last hour");
        assert_eq!(window_label(240), "Last 4 hours");
        assert_eq!(window_label(480), "Last 8 hours");
    }

    #[test]
    fn channels_keep_their_colour() {
        assert_eq!(channel_color("Public"), PUBLIC);
        assert_eq!(channel_color(" public "), PUBLIC);
        assert_eq!(channel_color("Direct"), DIRECT);
        assert_eq!(channel_color("#pgv-bot"), channel_color("#pgv-bot"));
        assert!(OTHERS.contains(&channel_color("#test")));
    }

    #[test]
    fn newest_card_sits_at_the_bottom_and_old_ones_drop_off() {
        let fonts = Fonts::load();
        let message = |id: i64| {
            format!(
                r#"{{"id":{id},"time":"09:0{}","channel":"Public","sender":"Unit {id}",
                "text":"hello","path":"direct"}}"#,
                id % 10
            )
        };
        let all: Vec<String> = (1..=12).map(message).collect();
        let feed: Feed = serde_json::from_str(&format!(
            r#"{{"time":"09:05","radio_connected":true,"messages":[{}],
            "activity":[],"heard":[]}}"#,
            all.join(",")
        ))
        .unwrap();
        let mut c = Canvas::new(1280, 720, &fonts);
        let status = Status {
            text: "RemoteTerm connected",
            ok: true,
            clock: &feed.time,
        };
        draw_feed(&mut c, &feed, &status);
        let at = |x: usize, y: usize| {
            let i = (y * c.width + x) * 3;
            [c.pixels[i], c.pixels[i + 1], c.pixels[i + 2]]
        };
        // Just inside the lowest card's bottom-left corner, clear of any text.
        assert_eq!(at(262, 700), CARD);
        // The space under the cards is the plain background.
        assert_eq!(at(262, 712), BG);
        // Twelve one-line cards do not fit: the top one starts below the header.
        assert_eq!(at(262, 70), BG);
    }

    #[test]
    fn smaller_text_fits_more_messages() {
        let fonts = Fonts::load();
        let all: Vec<String> = (1..=20)
            .map(|id| {
                format!(
                    r#"{{"id":{id},"time":"09:00","channel":"Public","sender":"U{id}",
                    "text":"hello","path":"direct"}}"#
                )
            })
            .collect();
        let feed: Feed = serde_json::from_str(&format!(
            r#"{{"time":"09:05","radio_connected":true,"messages":[{}],
            "activity":[],"heard":[]}}"#,
            all.join(",")
        ))
        .unwrap();
        let cards = |size: &str| {
            let mut c = Canvas::new(1280, 720, &fonts);
            c.set_text_size(size);
            let status = Status {
                text: "ok",
                ok: true,
                clock: "09:05",
            };
            draw_feed(&mut c, &feed, &status);
            // Count the cards down a column just inside their left edge.
            let mut count = 0;
            let mut inside = false;
            for y in 66..720 {
                let i = (y * c.width + 262) * 3;
                let on = c.pixels[i..i + 3] == CARD;
                if on && !inside {
                    count += 1;
                }
                inside = on;
            }
            count
        };
        let (normal, small, smaller) = (cards("normal"), cards("small"), cards("smaller"));
        assert!(normal >= 6, "{normal}");
        assert!(
            small > normal && smaller > small,
            "{normal} {small} {smaller}"
        );
        assert_eq!(cards("anything else"), normal);
    }

    #[test]
    fn any_screen_size_draws() {
        let fonts = Fonts::load();
        let feed: Feed = serde_json::from_str(
            r#"{"time":"09:05","radio_connected":true,"messages":[{"id":1,"time":"09:04",
            "channel":"Public","sender":"🚀 Unit","text":"hello 漢字","path":"direct"}],
            "activity":[{"channel":"Public","count":1}],"heard":["a","b","c","d","e"]}"#,
        )
        .unwrap();
        for (w, h) in [(1280, 720), (1920, 1080), (800, 480), (640, 480), (16, 16)] {
            let mut c = Canvas::new(w, h, &fonts);
            let status = Status {
                text: "RemoteTerm connected",
                ok: true,
                clock: &feed.time,
            };
            draw_feed(&mut c, &feed, &status);
            draw_waiting(&mut c, "Waiting", "detail");
        }
    }
}
