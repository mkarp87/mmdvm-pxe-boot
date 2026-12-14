//! The camera choice made on the Pi itself, kept on the SD card. It replaces
//! the boot server's camera list until it is removed, so a Pi set up at one
//! place can be finished at another where no boot server answers.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use dmrboot_core::camwall::{self, CameraWallConfig, WallScreen};
use serde::{Deserialize, Serialize};

use crate::{sd, sys};

pub const FILE: &str = "camsetup.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cam {
    pub name: String,
    pub url: String,
    pub full: Option<String>,
    /// 0 = not shown, else the screen.
    pub screen: u8,
    pub order: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Setup {
    pub unifi_url: String,
    /// Empty unless the user asked for the key to be kept.
    pub unifi_key: String,
    pub fingerprint: String,
    pub quality: String,
    pub cameras: Vec<Cam>,
    /// Tiles on each screen; 0 = one for every camera.
    pub tiles: [u32; 2],
    /// Seconds before a shared tile switches camera.
    pub seconds: u32,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            unifi_url: String::new(),
            unifi_key: String::new(),
            fingerprint: String::new(),
            quality: "medium".into(),
            cameras: Vec::new(),
            tiles: [0, 0],
            seconds: 8,
        }
    }
}

impl Setup {
    /// The wall this choice makes; `None` while nothing is picked, so that the
    /// boot server's list still applies.
    pub fn wall(&self) -> Result<Option<CameraWallConfig>, String> {
        let mut picked: Vec<&Cam> = self.cameras.iter().filter(|c| c.screen > 0).collect();
        if picked.is_empty() {
            return Ok(None);
        }
        picked.sort_by_key(|c| (c.screen, c.order));
        if !picked.iter().any(|c| c.screen == 1) {
            return Err("put at least one camera on screen 1".into());
        }
        let two = picked.iter().any(|c| c.screen == 2);
        let screen = |n: u8| {
            let names: Vec<&str> = picked
                .iter()
                .filter(|c| c.screen == n)
                .map(|c| c.name.as_str())
                .collect();
            let wanted = self.tiles[usize::from(n - 1)] as usize;
            let count = if wanted == 0 {
                names.len()
            } else {
                wanted.min(names.len())
            };
            let mut tiles = vec![Vec::new(); count];
            for (i, name) in names.into_iter().enumerate() {
                tiles[i % count.max(1)].push(name);
            }
            WallScreen {
                connector: if two {
                    format!("HDMI-A-{n}")
                } else {
                    String::new()
                },
                tiles: tiles
                    .iter()
                    .map(|t| t.join(", "))
                    .collect::<Vec<_>>()
                    .join("\n"),
                ..Default::default()
            }
        };
        let wall = CameraWallConfig {
            cameras: picked
                .iter()
                .map(|c| match &c.full {
                    Some(full) => format!("{} {} {full}", c.name, c.url),
                    None => format!("{} {}", c.name, c.url),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            screen1: screen(1),
            screen2: if two {
                screen(2)
            } else {
                WallScreen::default()
            },
            rotation_interval: self.seconds.max(1),
            ..Default::default()
        };
        camwall::yaml(&wall).map_err(|e| e.join(". "))?;
        Ok(Some(wall))
    }

    /// Takes a fresh camera list, keeping the choices already made. The first
    /// time, up to sixteen cameras go on screen 1.
    pub fn take(&mut self, loaded: Vec<dmrboot_unifi::Camera>) {
        let first = self.cameras.iter().all(|c| c.screen == 0);
        self.cameras = loaded
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                let old = self.cameras.iter().find(|o| o.name == c.name);
                Cam {
                    screen: match old {
                        Some(o) if !first => o.screen,
                        _ => u8::from(first && i < 16),
                    },
                    order: old.filter(|_| !first).map_or(i as u32 + 1, |o| o.order),
                    name: c.name,
                    url: c.url,
                    full: c.fullscreen_url,
                }
            })
            .collect();
    }
}

static CURRENT: Mutex<Option<Setup>> = Mutex::new(None);

fn current() -> MutexGuard<'static, Option<Setup>> {
    CURRENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads what an earlier run saved on the card.
pub fn load() {
    *current() = std::fs::read(sys::boot_dir().join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok());
}

pub fn get() -> Setup {
    current().clone().unwrap_or_default()
}

/// The saved file as bytes, for putting back after the card is rewritten.
pub fn saved_bytes() -> Option<Vec<u8>> {
    current()
        .as_ref()
        .and_then(|s| serde_json::to_vec_pretty(s).ok())
}

/// The camera wall chosen on this Pi, if any.
pub fn wall() -> Option<CameraWallConfig> {
    current().as_ref().and_then(|s| s.wall().ok().flatten())
}

/// Writes the card (or, with `None`, forgets the choice).
pub fn save(setup: Option<Setup>) -> Result<(), String> {
    let dir = sys::boot_dir();
    let data = match &setup {
        Some(s) => Some(serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?),
        None => None,
    };
    if sys::may_change_system() {
        // Nothing else may unmount or rewrite the card meanwhile.
        let _card = sd::card_lock();
        let mounted = std::fs::read_to_string("/proc/mounts")
            .map(|m| {
                m.lines()
                    .any(|l| l.split_whitespace().nth(1) == Some("/boot"))
            })
            .unwrap_or(false);
        if !mounted {
            return Err(
                "nothing to save to: this Pi did not start from its SD card. Write a card and \
                 start from it first"
                    .into(),
            );
        }
        sys::run("mount", &["-o", "remount,rw", "/boot"])?;
        let written = write(&dir, data.as_deref());
        let _ = sys::run("sync", &[]);
        if let Err(e) = sys::run("mount", &["-o", "remount,ro", "/boot"]) {
            return Err(format!("saved, but the card stayed writable: {e}"));
        }
        written?;
    } else {
        write(&dir, data.as_deref())?;
    }
    *current() = setup;
    Ok(())
}

/// Replaces the file in one step, so a power cut leaves old or new.
fn write(dir: &Path, data: Option<&[u8]>) -> Result<(), String> {
    let file = dir.join(FILE);
    let result = match data {
        Some(data) => {
            let temp = dir.join("camsetup.new");
            std::fs::write(&temp, data)
                .and_then(|()| std::fs::File::open(&temp)?.sync_all())
                .and_then(|()| std::fs::rename(&temp, &file))
        }
        None => match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    };
    result.map_err(|e| format!("could not write the card: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(name: &str) -> dmrboot_unifi::Camera {
        dmrboot_unifi::Camera {
            name: name.into(),
            url: format!("rtsps://c/{name}"),
            fullscreen_url: None,
        }
    }

    #[test]
    fn choices_become_a_wall_and_survive_a_reload() {
        let mut s = Setup::default();
        assert_eq!(s.wall().unwrap(), None);
        s.take(vec![cam("a"), cam("b"), cam("c")]);
        s.cameras[2].order = 0;
        s.tiles = [2, 0];
        let w = s.wall().unwrap().unwrap();
        assert_eq!(w.screen1.tiles, "c, b\na");
        assert_eq!(w.screen1.connector, "");

        s.cameras[1].screen = 2;
        s.cameras[0].screen = 0;
        s.take(vec![cam("a"), cam("b"), cam("c"), cam("d")]);
        let screens: Vec<u8> = s.cameras.iter().map(|c| c.screen).collect();
        assert_eq!(screens, [0, 2, 1, 0]);
        let w = s.wall().unwrap().unwrap();
        assert_eq!(w.screen2.connector, "HDMI-A-2");
        assert!(!w.cameras.contains("rtsps://c/a"));

        s.cameras[2].screen = 0;
        assert!(s.wall().is_err());
    }
}
