//! Draws the screen: a header, a timeline of the latest messages and a side
//! column of channel activity. Everything is laid out on a 1280x720 design and
//! scaled to the real screen.

use fontdue::{Font, FontSettings};

use crate::feed::{Feed, Message};

type Rgb = [u8; 3];

const BG: Rgb = [0x0A, 0x0A, 0x0A];
const FG: Rgb = [0xFA, 0xFA, 0xFA];
const MUTED: Rgb = [0xA3, 0xA3, 0xA3];
const FAINT: Rgb = [0x26, 0x26, 0x26];
const LINE: Rgb = [0x33, 0x33, 0x33];
const DOT: Rgb = [0x6B, 0x72, 0x80];
const ACCENT: Rgb = [0x34, 0xD3, 0x99];
const WARN: Rgb = [0xFB, 0xBF, 0x24];

const ROW: f32 = 96.0;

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
        };
        for p in c.pixels.chunks_exact_mut(3) {
            p.copy_from_slice(&BG);
        }
        c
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

fn header(c: &mut Canvas, status: &Status) {
    let (w, _) = c.design_size();
    let x = c.text(Face::Light, 36.0, 48.0, 64.0, FG, "MeshCore");
    let color = if status.ok { MUTED } else { WARN };
    let clock_w = c.measure(Face::Mono, 36.0, status.clock);
    let room = w - 48.0 - clock_w - x - 32.0;
    let text = c.fit(Face::Regular, 15.0, room, status.text);
    c.text(Face::Regular, 15.0, x + 16.0, 64.0, color, &text);
    c.text(Face::Mono, 36.0, w - 48.0 - clock_w, 64.0, FG, status.clock);
}

fn message_row(c: &mut Canvas, m: &Message, top: f32, width: f32, newest: bool, last: bool) {
    c.text(Face::Mono, 17.0, 48.0, top + 20.0, MUTED, &m.time);

    let dot_x = 48.0 + 64.0 + 26.0;
    if !last {
        c.rect(dot_x - 0.5, top + 22.0, 1.0, ROW - 10.0, LINE);
    }
    let color = if newest { ACCENT } else { DOT };
    c.dot(dot_x, top + 14.0, 6.0, color);

    let x = dot_x + 26.0;
    let room = width - x;
    let name = c.fonts.clean(&m.sender);
    let sender = c.fit(Face::SemiBold, 16.0, room * 0.5, &name);
    let after = c.text(Face::SemiBold, 16.0, x, top + 20.0, FG, &sender);
    let mut meta = c.fonts.clean(&m.channel);
    if !m.path.is_empty() {
        meta.push_str("  ·  ");
        meta.push_str(&m.path);
    }
    let meta = c.fit(Face::Regular, 16.0, width - after - 14.0, &meta);
    c.text(Face::Regular, 16.0, after + 14.0, top + 20.0, MUTED, &meta);

    for (i, line) in c
        .wrap(Face::Regular, 24.0, room, 2, &m.text)
        .iter()
        .enumerate()
    {
        c.text(
            Face::Regular,
            24.0,
            x,
            top + 51.0 + i as f32 * 30.0,
            FG,
            line,
        );
    }
}

fn sidebar(c: &mut Canvas, feed: &Feed, left: f32) {
    let (w, h) = c.design_size();
    c.rect(left, 100.0, 1.0, h - 100.0 - 24.0, FAINT);
    let x = left + 32.0;
    let width = w - 48.0 - x;
    c.text(Face::SemiBold, 15.0, x, 116.0, MUTED, "Last 15 minutes");
    let most = feed.activity.iter().map(|a| a.count).max().unwrap_or(0);
    let mut y = 152.0;
    for a in feed.activity.iter().take(5) {
        let count = a.count.to_string();
        let count_w = c.measure(Face::Mono, 17.0, &count);
        let name = c.fit(
            Face::Regular,
            17.0,
            width - count_w - 12.0,
            &c.fonts.clean(&a.channel),
        );
        c.text(Face::Regular, 17.0, x, y, FG, &name);
        c.text(Face::Mono, 17.0, x + width - count_w, y, MUTED, &count);
        c.rect(x, y + 10.0, width, 4.0, FAINT);
        let part = a.count as f32 / most.max(1) as f32;
        c.rect(x, y + 10.0, width * part, 4.0, ACCENT);
        y += 50.0;
    }
    if feed.activity.is_empty() {
        c.text(Face::Regular, 17.0, x, y, MUTED, "Quiet");
        y += 50.0;
    }

    y += 22.0;
    c.text(Face::SemiBold, 15.0, x, y, MUTED, "Heard recently");
    for name in &feed.heard {
        y += 32.0;
        if y > h - 24.0 {
            break;
        }
        let name = c.fit(Face::Regular, 18.0, width, &c.fonts.clean(name));
        c.text(Face::Regular, 18.0, x, y, FG, &name);
    }
}

/// The normal screen.
pub fn draw_feed(c: &mut Canvas, feed: &Feed, status: &Status) {
    let (w, h) = c.design_size();
    header(c, status);
    let side = w - 48.0 - 264.0;
    let width = side - 48.0;
    let top = 112.0;
    let rows = (((h - top) / ROW).floor() as usize).max(1);
    let shown = &feed.messages[feed.messages.len().saturating_sub(rows)..];
    for (i, m) in shown.iter().enumerate() {
        let last = i + 1 == shown.len();
        message_row(c, m, top + i as f32 * ROW, width, last, last);
    }
    if shown.is_empty() {
        c.text(
            Face::Regular,
            24.0,
            48.0,
            top + 32.0,
            MUTED,
            "No messages yet",
        );
    }
    sidebar(c, feed, side);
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
