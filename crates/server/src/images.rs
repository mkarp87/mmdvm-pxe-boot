//! Boot image sets: `data/images/<version>/` holding the Raspberry Pi firmware
//! files, `kernel8.img`, `initramfs.cpio.gz`, DTBs and overlays, plus a
//! `manifest.json`. One set serves Pi 3B+, Pi 4 and Pi 5.

use dmrboot_core::DeviceRole;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::db::Db;

/// Files every image set must contain.
pub const REQUIRED: &[&str] = &[
    "kernel8.img",
    "initramfs.cpio.gz",
    "bootcode.bin",
    "start.elf",
    "fixup.dat",
    "bcm2710-rpi-3-b-plus.dtb",
];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub built: String,
    #[serde(default)]
    pub kernel: String,
    #[serde(default)]
    pub mmdvmhost: String,
    #[serde(default)]
    pub dmrgateway: String,
    #[serde(default)]
    pub p25gateway: String,
    #[serde(default)]
    pub mmdvmdisplay: String,
    #[serde(default)]
    pub dstargateway: String,
    #[serde(default)]
    pub nxdngateway: String,
    #[serde(default)]
    pub notes: String,
    /// Roles the image can run (older images list none: MMDVM only).
    #[serde(default)]
    pub roles: Vec<String>,
    /// The image type it was built as (`mmdvm`, `adsb`, ...); empty on older images.
    #[serde(default)]
    pub kind: String,
}

impl Manifest {
    /// The image type, guessing for images built before types existed.
    pub fn kind(&self) -> String {
        if !self.kind.is_empty() {
            self.kind.clone()
        } else if self.roles.is_empty() || self.roles.iter().any(|r| r == "mmdvm") {
            "mmdvm".into()
        } else {
            self.roles[0].clone()
        }
    }

    pub fn runs(&self, role: &str) -> bool {
        if self.roles.is_empty() {
            role == "mmdvm"
        } else {
            self.roles.iter().any(|r| r == role)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub version: String,
    pub manifest: Manifest,
    pub size: u64,
    pub files: usize,
    pub missing: Vec<String>,
}

pub struct Images {
    root: PathBuf,
}

pub fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 40
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !v.starts_with('.')
}

fn dir_stats(dir: &Path) -> (u64, usize) {
    let mut size = 0;
    let mut files = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(m) = e.metadata() {
                    size += m.len();
                    files += 1;
                }
            }
        }
    }
    (size, files)
}

impl Images {
    pub fn new(data_dir: &Path) -> Self {
        Images {
            root: data_dir.join("images"),
        }
    }

    pub fn dir(&self, version: &str) -> Option<PathBuf> {
        if !valid_version(version) {
            return None;
        }
        let d = self.root.join(version);
        d.is_dir().then_some(d)
    }

    fn complete(&self, version: &str) -> bool {
        self.dir(version)
            .is_some_and(|d| REQUIRED.iter().all(|f| d.join(f).is_file()))
    }
    pub fn list(&self) -> Vec<ImageInfo> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !valid_version(&name) || !e.path().is_dir() {
                    continue;
                }
                let manifest = std::fs::read_to_string(e.path().join("manifest.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or(Manifest {
                        version: name.clone(),
                        ..Default::default()
                    });
                let (size, files) = dir_stats(&e.path());
                let missing = REQUIRED
                    .iter()
                    .filter(|f| !e.path().join(f).is_file())
                    .map(|s| s.to_string())
                    .collect();
                out.push(ImageInfo {
                    version: name,
                    manifest,
                    size,
                    files,
                    missing,
                });
            }
        }
        out.sort_by(|a, b| b.version.cmp(&a.version));
        out
    }

    /// The active version: the `active_image` setting if it still exists,
    /// otherwise the highest version present.
    pub fn active(&self, db: &Db) -> Option<String> {
        if let Some(v) = db.setting("active_image") {
            if self.complete(&v) {
                return Some(v);
            }
        }
        self.list()
            .into_iter()
            .find(|i| i.missing.is_empty())
            .map(|i| i.version)
    }

    /// The setting that holds the active image of one type.
    pub fn active_key(kind: &str) -> String {
        if kind == "mmdvm" {
            "active_image".into()
        } else {
            format!("active_image_{kind}")
        }
    }

    /// The active image for a role: the one made active for that type, or
    /// else the newest complete image that can run the role, or else the
    /// MMDVM active image.
    pub fn active_for(&self, db: &Db, role: DeviceRole) -> Option<String> {
        let kind = role.as_str();
        if role != DeviceRole::Mmdvm {
            if let Some(v) = db.setting(&Self::active_key(kind)) {
                if self.complete(&v) {
                    return Some(v);
                }
            }
            if let Some(i) = self
                .list()
                .into_iter()
                .find(|i| i.missing.is_empty() && i.manifest.runs(kind))
            {
                return Some(i.version);
            }
        }
        self.active(db)
    }

    /// The image a device boots: its own pin, else its group's image, else
    /// the active image for its role.
    pub fn for_device(&self, db: &Db, d: &crate::db::Device) -> Option<String> {
        d.image_pin
            .clone()
            .filter(|v| self.complete(v))
            .or_else(|| self.group_image(db, d))
            .or_else(|| self.active_for(db, d.config.role))
    }

    /// The group's image for this device, when the group sets one that exists.
    pub fn group_image(&self, db: &Db, d: &crate::db::Device) -> Option<String> {
        let g = db.group(d.group_id?)?;
        g.image.filter(|v| self.complete(v))
    }

    /// Install a `.tar.gz` image set. The archive must contain `manifest.json`
    /// at its top level (optionally inside one folder).
    pub fn install_tar_gz(&self, bytes: &[u8]) -> Result<String> {
        std::fs::create_dir_all(&self.root)?;
        let tmp = self.root.join(format!(".incoming-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp)?;
        let result = (|| -> Result<String> {
            let gz = flate2::read::GzDecoder::new(bytes);
            let mut ar = tar::Archive::new(gz);
            for entry in ar.entries()? {
                let mut entry = entry?;
                let kind = entry.header().entry_type();
                if !(kind.is_file() || kind.is_dir()) {
                    continue; // no symlinks, devices or hard links
                }
                // `unpack_in` refuses paths that escape the target directory.
                entry.unpack_in(&tmp)?;
            }
            let mut base = tmp.clone();
            if !base.join("manifest.json").is_file() {
                let subdirs: Vec<_> = std::fs::read_dir(&tmp)?
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .collect();
                if subdirs.len() == 1 && subdirs[0].path().join("manifest.json").is_file() {
                    base = subdirs[0].path();
                } else {
                    bail!("manifest.json not found in the archive");
                }
            }
            let mut s = String::new();
            std::fs::File::open(base.join("manifest.json"))?.read_to_string(&mut s)?;
            let m: Manifest = serde_json::from_str(&s).context("manifest.json is not valid")?;
            if !valid_version(&m.version) {
                bail!("manifest version {:?} is not a valid name", m.version);
            }
            for f in REQUIRED {
                if !base.join(f).is_file() {
                    bail!("image set is missing {f}");
                }
            }
            let dest = self.root.join(&m.version);
            if dest.exists() {
                bail!("image {} already exists; delete it first", m.version);
            }
            std::fs::rename(&base, &dest)?;
            Ok(m.version)
        })();
        let _ = std::fs::remove_dir_all(&tmp);
        result
    }

    pub fn delete(&self, version: &str) -> Result<()> {
        let d = self.dir(version).context("no such image")?;
        std::fs::remove_dir_all(d)?;
        Ok(())
    }
}

#[cfg(test)]
mod type_tests {
    use super::*;

    fn add(root: &Path, v: &str, kind: &str, roles: &str) {
        let d = root.join("images").join(v);
        std::fs::create_dir_all(&d).unwrap();
        for f in REQUIRED {
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::fs::write(
            d.join("manifest.json"),
            format!(r#"{{"version":"{v}","kind":"{kind}","roles":[{roles}]}}"#),
        )
        .unwrap();
    }

    #[test]
    fn each_type_has_its_own_active_image() {
        let root = std::env::temp_dir().join(format!("dmrboot-types-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        add(&root, "1.0", "mmdvm", r#""mmdvm""#);
        add(&root, "2.0", "adsb", r#""adsb""#);
        add(&root, "0.9", "", "");
        let db = Db::memory();
        let im = Images::new(&root);
        db.set_setting("active_image", "1.0").unwrap();
        assert_eq!(
            im.active_for(&db, DeviceRole::Mmdvm).as_deref(),
            Some("1.0")
        );
        // No ADS-B image made active: the newest that runs the role.
        assert_eq!(im.active_for(&db, DeviceRole::Adsb).as_deref(), Some("2.0"));
        // A group image wins over the role's active image; a device pin over both.
        let id = db
            .insert_pending(
                "1234abcd",
                "dc:a6:32:00:00:01",
                "pi4",
                "X",
                "192.0.2.5",
                &Default::default(),
            )
            .unwrap();
        let g = db.add_group("pilot", "").unwrap();
        db.update_group(g, "pilot", Some("2.0"), "").unwrap();
        db.set_device_group(id, Some(g)).unwrap();
        let d = db.device(id).unwrap().unwrap();
        assert_eq!(im.for_device(&db, &d).as_deref(), Some("2.0"));
        db.save_config(id, &d.config, Some("0.9"), false).unwrap();
        let d = db.device(id).unwrap().unwrap();
        assert_eq!(im.for_device(&db, &d).as_deref(), Some("0.9"));
        db.delete_group(g).unwrap();
        assert_eq!(db.device(id).unwrap().unwrap().group_id, None);
        // Old images without a manifest kind count as MMDVM.
        let old = im.list().into_iter().find(|i| i.version == "0.9").unwrap();
        assert_eq!(old.manifest.kind(), "mmdvm");
        assert!(old.manifest.runs("mmdvm") && !old.manifest.runs("adsb"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
