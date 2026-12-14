//! Builds a ready-to-burn SD card image (`.img.gz`) without root: an MBR with
//! one FAT32 partition in the two-slot layout described in
//! `dmrboot_core::sdcard`, with the image in slot A and slot B empty. The
//! same kernel and initramfs as network boot. Also packs one image's slot
//! files for a Pi that fills a slot on its own card.

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use dmrboot_core::boot::BootParams;
use dmrboot_core::sdcard::{self, LAYOUT_SLOTS};
use dmrboot_core::wire::{BootSource, CardInfo, DeviceFile, EnrollFile};
use dmrboot_core::DeviceRole;
use fatfs::{FatType, FileSystem, FormatVolumeOptions, FsOptions};
use sha2::{Digest, Sha256};

use crate::db::Device;
use crate::images::Images;
use crate::AppState;

const MIB: u64 = 1024 * 1024;
const PART_START: u64 = MIB; // sector 2048
/// Room for two slots (about 50 MB each today) and growth.
const SLOT_CARD_MIN: u64 = 512 * MIB;

pub struct Built {
    pub filename: String,
    pub gz: Vec<u8>,
    pub image_version: String,
    /// Size and SHA-256 of the uncompressed image, so a Pi writing it to its
    /// own card can check what it wrote.
    pub raw_size: u64,
    pub raw_sha256: String,
}

fn collect(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            collect(&p, base, out)?;
        } else {
            let rel = p.strip_prefix(base)?.to_string_lossy().replace('\\', "/");
            out.push((rel, p));
        }
    }
    Ok(())
}

/// `device` is `None` for the universal card. `version` overrides the image
/// (a Pi writing its own card asks for the image it is running).
pub fn build(state: &AppState, device: Option<&Device>, version: Option<&str>) -> Result<Built> {
    let images = Images::new(&state.data_dir);
    let version = version
        .map(String::from)
        .or_else(|| device.and_then(|d| images.for_device(&state.db, d)))
        .or_else(|| images.active(&state.db))
        .context("no boot image installed yet; add one on the Boot images page")?;
    let dir = images.dir(&version).context("image directory missing")?;

    let server_url = state.public_url();
    if server_url.is_empty() {
        bail!("set the server's public URL in Site settings first; the card needs it to reach this server");
    }

    let mut all = Vec::new();
    collect(&dir, &dir, &mut all)?;
    let mut files: Vec<(String, PathBuf)> = all
        .into_iter()
        .filter(|(rel, _)| !sdcard::is_generated(rel))
        .map(|(rel, p)| {
            if sdcard::is_root_firmware(&rel) {
                (rel, p)
            } else {
                (format!("{}/{rel}", sdcard::slot_dir('a')), p)
            }
        })
        .collect();

    let serial = device.map(|d| d.serial.clone()).unwrap_or_default();
    let params = BootParams {
        serial: &serial,
        server_url: &server_url,
        source: BootSource::Sd,
        light: false,
        uboot: false,
    };
    let approved = device.filter(|d| d.is_approved());
    let cfg = approved.map(|d| &d.config);
    // A Pi 3B+ starts U-Boot from the card's slot C when the image has one;
    // U-Boot then runs the boot order (network, slot 1, slot 2).
    let uboot_server = if dir.join(dmrboot_core::boot::UBOOT).is_file() {
        dmrboot_core::boot::http_target(&server_url)
    } else {
        None
    };
    let order = boot_order_for(&state.db, cfg);
    let uboot = uboot_server.is_some();
    // Both slots start with the same known image. Later updates preserve the
    // previous version. Recovery firmware is deliberately not replaced by slot updates.
    let copies: Vec<_> = files
        .iter()
        .filter_map(|(rel, p)| {
            rel.strip_prefix("slot-a/")
                .map(|name| (name.to_string(), p.clone()))
        })
        .collect();
    for (name, p) in copies {
        files.push((format!("slot-b/{name}"), p.clone()));
        if uboot && sdcard::is_recovery_file(&name) {
            files.push((format!("{}/{name}", sdcard::RECOVERY_DIR), p.clone()));
            // Firmware ignores an invalid os_prefix; a root copy can recover
            // if slot C is missing (not if firmware launches a damaged binary).
            files.push((name, p));
        }
    }
    let config = |trial| {
        if uboot {
            sdcard::recovery_card_config_txt(cfg, &params, trial)
        } else {
            sdcard::card_config_txt(cfg, &params, trial, false)
        }
    };

    let mut generated: Vec<(String, Vec<u8>)> = vec![
        ("config.txt".into(), config(false).into_bytes()),
        ("tryboot.txt".into(), config(true).into_bytes()),
        (sdcard::SLOT_FILE.into(), sdcard::slot_pointer('a')),
        (sdcard::TRYSLOT_FILE.into(), sdcard::slot_pointer('b')),
        (
            format!("{}/cmdline.txt", sdcard::slot_dir('a')),
            sdcard::slot_cmdline(cfg, &params, 'a').into_bytes(),
        ),
    ];
    generated.push((
        "slot-b/cmdline.txt".to_string(),
        sdcard::slot_cmdline(cfg, &params, 'b').into_bytes(),
    ));
    // The sums are also useful for periodic integrity checks on non-U-Boot Pis.
    let sums = slot_sums_for(&dir)?.into_bytes();
    for slot in ['a', 'b'] {
        generated.push((
            format!("{}/{}", sdcard::slot_dir(slot), sdcard::SUMS_FILE),
            sums.clone(),
        ));
        generated.push((
            format!("{}/{}", sdcard::slot_dir(slot), sdcard::ATTEMPT_FILE),
            sdcard::attempt_record(0).to_vec(),
        ));
    }
    if let Some(server) = uboot_server {
        generated.push((
            sdcard::UBOOT_ENV_FILE.into(),
            sdcard::card_uboot_env(
                &sdcard::slot_cmdline(cfg, &params, 'a'),
                &sdcard::slot_cmdline(cfg, &params, 'b'),
                server,
                &sdcard::parse_boot_order(&order),
            )
            .into_bytes(),
        ));
    }
    let enroll = EnrollFile {
        server_url: server_url.clone(),
        enroll_key: if state.db.setting_bool("enroll_key_required", false) {
            state.db.setting_or("enroll_key", "")
        } else {
            String::new()
        },
    };
    generated.push(("enroll.json".into(), serde_json::to_vec_pretty(&enroll)?));
    if let Some(d) = approved {
        let config = if d.sd_include_password {
            d.config.clone()
        } else {
            d.config.without_secrets()
        };
        let df = DeviceFile {
            serial: d.serial.clone(),
            revision: d.revision,
            config,
            ssh: state.db.effective_login(d.id)?,
        };
        let data = serde_json::to_vec_pretty(&df)?;
        generated.push((
            "device-backup.sha256".into(),
            hex::encode(Sha256::digest(&data)).into_bytes(),
        ));
        generated.push(("device-backup.json".into(), data.clone()));
        generated.push(("device.json".into(), data));
    }

    let kind = Images::new(&state.data_dir)
        .list()
        .iter()
        .find(|i| i.version == version)
        .map(|i| i.manifest.kind())
        .unwrap_or_default();
    let role = cfg.map(|c| c.role);
    if kind == "meshcore_display" || role == Some(DeviceRole::MeshcoreDisplay) {
        // Edited on a PC when needed; also how a Pi Zero 2 W learns its Wi-Fi.
        // Wi-Fi has to be on the card; the RemoteTerm password only goes on it
        // when the device page says passwords may.
        let include = device.is_some_and(|d| d.sd_include_password);
        generated.push((
            dmrboot_core::meshcore::CARD_FILE.into(),
            dmrboot_core::meshcore::card_file(cfg, include).into_bytes(),
        ));
    } else if kind == "camera_wall" || role == Some(DeviceRole::CameraWall) {
        generated.push((
            dmrboot_core::camwall::CARD_FILE.into(),
            dmrboot_core::camwall::card_file(cfg).into_bytes(),
        ));
    }
    let card = CardInfo {
        serial: approved.map(|d| d.serial.clone()).unwrap_or_default(),
        image_version: version.clone(),
        revision: approved.map(|d| d.revision).unwrap_or(0),
        built_at: crate::db::now(),
        password_included: approved.is_some_and(|d| d.sd_include_password),
        layout: LAYOUT_SLOTS,
        main: "a".into(),
        slot_a: version.clone(),
        slot_b: version.clone(),
        boot_order: if uboot { order.clone() } else { String::new() },
        ..Default::default()
    };
    generated.push(("card.json".into(), serde_json::to_vec_pretty(&card)?));

    let (gz, raw_size, raw_sha256) =
        make_image(state, &files, &generated, *b"DMRBOOT    ", SLOT_CARD_MIN)?;

    let filename = match device {
        Some(d) => format!("dmrboot-{}-{}.img.gz", d.config.hostname, version),
        None => format!("dmrboot-universal-{version}.img.gz"),
    };
    Ok(Built {
        filename,
        gz,
        image_version: version,
        raw_size,
        raw_sha256,
    })
}

/// `dmrsums.env` for an image folder: SHA-256 of its kernel and image.
fn slot_sums_for(dir: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let sum = |name: &str| -> Result<String> {
        let mut f = std::fs::File::open(dir.join(name)).with_context(|| format!("read {name}"))?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        Ok(hex::encode(h.finalize()))
    };
    Ok(sdcard::slot_sums(
        &sum(dmrboot_core::boot::KERNEL)?,
        &sum(dmrboot_core::boot::INITRAMFS)?,
    ))
}

/// Writes an MBR + FAT32 image holding `files` (from disk) and `generated`
/// (in memory) and returns it gzip-compressed, with the raw size and SHA-256.
pub(crate) fn make_image(
    state: &AppState,
    files: &[(String, PathBuf)],
    generated: &[(String, Vec<u8>)],
    label: [u8; 11],
    min_size: u64,
) -> Result<(Vec<u8>, u64, String)> {
    let payload: u64 = files
        .iter()
        .map(|(_, p)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
        .sum::<u64>()
        + generated.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
    let part_size = ((payload + payload / 4 + 32 * MIB).div_ceil(MIB) * MIB).max(min_size);
    let total = PART_START + part_size;

    let tmp_dir = state.data_dir.join("tmp");
    std::fs::create_dir_all(&tmp_dir)?;
    let img_path = tmp_dir.join(format!("sd-{}-{}.img", std::process::id(), rand_suffix()));
    let result = (|| -> Result<(Vec<u8>, u64, String)> {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&img_path)?;
        f.set_len(total)?;
        write_mbr(&mut f, PART_START / 512, part_size / 512)?;

        {
            let mut slice = fscommon::StreamSlice::new(&mut f, PART_START, total)?;
            let cluster = if part_size >= 512 * MIB { 4096 } else { 512 };
            fatfs::format_volume(
                &mut slice,
                FormatVolumeOptions::new()
                    .fat_type(FatType::Fat32)
                    .bytes_per_cluster(cluster)
                    .volume_label(label),
            )?;
        }
        {
            let slice = fscommon::StreamSlice::new(&mut f, PART_START, total)?;
            let fs = FileSystem::new(slice, FsOptions::new())?;
            {
                let root = fs.root_dir();
                for (rel, src) in files {
                    let data = std::fs::read(src)?;
                    write_file(&root, rel, &data)?;
                }
                for (rel, data) in generated {
                    write_file(&root, rel, data)?;
                }
            }
            fs.unmount()?;
        }
        f.flush()?;
        f.seek(SeekFrom::Start(0))?;
        let mut gz = HashingWriter {
            inner: flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()),
            hash: Sha256::new(),
        };
        std::io::copy(&mut f, &mut gz)?;
        let sha = hex::encode(gz.hash.finalize());
        Ok((gz.inner.finish()?, total, sha))
    })();
    let _ = std::fs::remove_file(&img_path);
    result
}

/// Card for a Pi 3B+ that should always boot from the network: only the
/// active image's `bootcode.bin` and a README. The Pi 3B+ boot ROM always
/// reads the SD card first; this `bootcode.bin` then boots over Ethernet,
/// with the bug fixes the ROM lacks. The label is not DMRBOOT, so the agent
/// never rewrites this card.
pub fn build_pi3_netboot_card(state: &AppState) -> Result<Built> {
    let images = Images::new(&state.data_dir);
    let version = images
        .active(&state.db)
        .context("no boot image installed yet; add one on the Boot images page")?;
    let dir = images.dir(&version).context("image directory missing")?;
    let bootcode = dir.join("bootcode.bin");
    if !bootcode.is_file() {
        bail!("the active image has no bootcode.bin");
    }
    let readme = include_str!("../../../os/pi3-netboot-card/README.txt")
        .replace("{VERSION}", &version)
        .replace("{SERVER}", &state.public_url());
    let files = vec![("bootcode.bin".to_string(), bootcode)];
    let generated = vec![("README.txt".to_string(), readme.into_bytes())];
    let (gz, raw_size, raw_sha256) =
        make_image(state, &files, &generated, *b"DMRNETBOOT ", 64 * MIB)?;
    Ok(Built {
        filename: format!("dmrboot-pi3-netboot-{version}.img.gz"),
        gz,
        image_version: version,
        raw_size,
        raw_sha256,
    })
}

/// One image's slot files (kernel, initramfs, device trees, overlays) as a
/// gzip tar, `SHA256SUMS` first. Returns the tar.gz and the total size of
/// the files.
pub fn slot_files(state: &AppState, version: &str) -> Result<(Vec<u8>, u64)> {
    let images = Images::new(&state.data_dir);
    let dir = images.dir(version).context("no such image on the server")?;
    let mut files = Vec::new();
    collect(&dir, &dir, &mut files)?;
    files.retain(|(rel, _)| !sdcard::is_generated(rel) && !sdcard::is_root_firmware(rel));
    files.sort();
    let mut sums = String::new();
    let mut total = 0u64;
    for (rel, p) in &files {
        let data = std::fs::read(p)?;
        total += data.len() as u64;
        sums.push_str(&format!("{}  {rel}\n", hex::encode(Sha256::digest(&data))));
    }
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    let mut add = |name: &str, data: &[u8]| -> Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, name, data)?;
        Ok(())
    };
    add("SHA256SUMS", sums.as_bytes())?;
    for (rel, p) in &files {
        add(rel, &std::fs::read(p)?)?;
    }
    Ok((tar.into_inner()?.finish()?, total))
}

/// Hashes what passes through on its way to the gzip encoder.
struct HashingWriter<W: Write> {
    inner: W,
    hash: Sha256,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn rand_suffix() -> String {
    use rand::Rng;
    let mut b = [0u8; 4];
    rand::rng().fill_bytes(&mut b);
    hex::encode(b)
}

fn write_file<IO: fatfs::ReadWriteSeek>(
    root: &fatfs::Dir<IO>,
    rel: &str,
    data: &[u8],
) -> Result<()> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    let Some((name, dirs)) = parts.split_last() else {
        return Ok(());
    };
    let mut dir = root.clone();
    for d in dirs {
        dir = match dir.open_dir(d) {
            Ok(x) => x,
            Err(_) => dir.create_dir(d)?,
        };
    }
    let mut file = dir.create_file(name)?;
    file.truncate()?;
    file.write_all(data)?;
    Ok(())
}

/// One primary partition, type 0x0C (FAT32 LBA).
fn write_mbr(f: &mut std::fs::File, start_lba: u64, sectors: u64) -> Result<()> {
    let mut mbr = [0u8; 512];
    // Disk signature
    mbr[440..444].copy_from_slice(&0x444d_5242u32.to_le_bytes());
    let e = &mut mbr[446..462];
    e[0] = 0x00; // not active (the Pi does not care)
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]); // CHS: use LBA
    e[4] = 0x0C;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&(start_lba as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&mbr)?;
    Ok(())
}

/// Site setting with the card boot order every Pi 3B+ uses unless it has its own.
pub const BOOT_ORDER_SETTING: &str = "card_boot_order";

/// The site's card boot order.
pub fn site_boot_order(db: &crate::db::Db) -> String {
    sdcard::normalize_boot_order(&db.setting_or(BOOT_ORDER_SETTING, sdcard::DEFAULT_BOOT_ORDER))
}

/// A Pi's card boot order: its own when set, otherwise the site's.
pub fn boot_order_for(db: &crate::db::Db, cfg: Option<&dmrboot_core::DeviceConfig>) -> String {
    match cfg.map(|c| c.boot_order.trim()).filter(|o| !o.is_empty()) {
        Some(o) => sdcard::normalize_boot_order(o),
        None => site_boot_order(db),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mbr_layout() {
        let dir = std::env::temp_dir().join(format!("dmrboot-mbr-{}", std::process::id()));
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&dir)
            .unwrap();
        f.set_len(MIB * 2).unwrap();
        write_mbr(&mut f, 2048, 4096).unwrap();
        let b = std::fs::read(&dir).unwrap();
        assert_eq!(&b[510..512], &[0x55, 0xAA]);
        assert_eq!(b[446 + 4], 0x0C);
        assert_eq!(u32::from_le_bytes(b[454..458].try_into().unwrap()), 2048);
        std::fs::remove_file(dir).unwrap();
    }
}
