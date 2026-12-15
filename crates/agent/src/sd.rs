//! SD card provisioning: the Pi writes its own card so it always has an
//! up-to-date offline fallback.
//!
//! Safety rules, in order:
//! - Only a blank card (no partitions, or one empty FAT/exFAT partition as
//!   cards come from the shop) or a DMRBOOT card this system wrote is ever
//!   written. Pi-Star, Raspberry Pi OS, the Pi 3B+ network-boot card and
//!   anything else are left alone.
//! - Only with settings from the server and the image the Pi is running.
//! - Automatic writes wait until the card has been in the slot for a minute
//!   and the Pi has run its current settings with every mode linked for the
//!   site's settle time, so a bad image or config never replaces a good card.
//! - Sector 0 is cleared first and written last, so a write that is cut off
//!   leaves a card that reads as blank (and is rewritten), never a half card
//!   that looks valid.
//! - A card has two image slots (see `dmrboot_core::sdcard`). A new image
//!   goes into the spare slot; the slot holding the last good image is not
//!   touched. A Pi running from its card tries a new image with a one-shot
//!   firmware trial boot and keeps it only once every mode has been linked
//!   for the settle time; otherwise it, or the firmware after a hang or
//!   power cut, goes back to the main slot.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use dmrboot_core::boot::{BootParams, INITRAMFS, KERNEL};
use dmrboot_core::sdcard;
use dmrboot_core::wire::{
    BootSource, CardInfo, ConfigSource, DeviceFile, EnrollFile, LinkState, SdPolicy, SdState,
    SdStatus, SdTrial, SD_LABEL,
};
use dmrboot_core::PiModel;
use sha2::{Digest, Sha256};

use crate::client::Client;
use crate::state::{Enrollment, Shared};
use crate::sys::{self, now};

const MIB: u64 = 1024 * 1024;
/// A card must sit in the slot this long before an automatic write.
const INSERT_SETTLE: Duration = Duration::from_secs(60);
/// After a failed automatic write, wait this long before trying again.
const RETRY_AFTER: Duration = Duration::from_secs(3600);
const POLL: Duration = Duration::from_secs(15);
/// How often to re-initialise the SD controller while no card is found.
const RESCAN_EVERY: Duration = Duration::from_secs(20);

pub fn device_path() -> PathBuf {
    if let Ok(p) = std::env::var("DMRBOOT_SD_DEVICE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    find_card_device(Path::new("/dev")).unwrap_or_else(|| PathBuf::from("/dev/mmcblk0"))
}

/// The card's block device. Its number depends on the controller in use (the
/// card is mmcblk0 on the default controller, mmcblk2 with the `mmc` overlay
/// U-Boot needs), so look for it instead of assuming one.
fn find_card_device(dev_dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(dev_dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let n = name.strip_prefix("mmcblk")?.parse::<u32>().ok()?;
            Some((n, e.path()))
        })
        .collect();
    found.sort();
    found.into_iter().next().map(|(_, p)| p)
}

// ---------------- reading the card ----------------

/// What is on a card.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub state: SdState,
    pub size: u64,
    pub card: Option<CardInfo>,
    pub note: String,
}

impl Probe {
    fn none() -> Self {
        Probe {
            state: SdState::None,
            size: 0,
            card: None,
            note: String::new(),
        }
    }
}

/// The Pi's SD slot has no card-detect switch, so Linux only looks for a card
/// when the controller starts. Unbinding and binding the controller's driver
/// makes it look again, which lets a card inserted after boot show up.
/// Returns whether a controller was found and re-initialised.
fn rescan_controller_in(sys: &Path) -> bool {
    // The first SD host (mmc0 on the default controller, mmc2 with the
    // `mmc` overlay).
    let mut hosts: Vec<PathBuf> = std::fs::read_dir(sys.join("class/mmc_host"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    hosts.sort();
    let Some(host) = hosts.first().map(|h| h.join("device")) else {
        return false;
    };
    let Ok(dev) = std::fs::canonicalize(&host) else {
        return false;
    };
    let Some(name) = dev.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return false;
    };
    let Ok(driver) = std::fs::canonicalize(host.join("driver")) else {
        return false;
    };
    let unbind = std::fs::write(driver.join("unbind"), &name);
    std::thread::sleep(Duration::from_millis(300));
    let bind = std::fs::write(driver.join("bind"), &name);
    unbind.is_ok() && bind.is_ok()
}

/// What the kernel reports about SD controllers and cards, for the log.
fn sd_diagnostics() -> String {
    fn names(dir: &str) -> String {
        match std::fs::read_dir(dir) {
            Ok(rd) => {
                let mut v: Vec<String> = rd
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .filter(|n| n.starts_with("mmc"))
                    .collect();
                v.sort();
                if v.is_empty() {
                    "none".into()
                } else {
                    v.join(" ")
                }
            }
            Err(_) => "unreadable".into(),
        }
    }
    let kernel: Vec<String> = sys::run("dmesg", &[])
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("mmc") || l.contains("sdhci") || l.contains("sdhost"))
        .map(|l| l.trim().to_string())
        .take(6)
        .collect();
    format!(
        "controllers: {}; devices: {}; kernel: {}",
        names("/sys/class/mmc_host"),
        names("/dev"),
        if kernel.is_empty() {
            "no mmc messages".into()
        } else {
            kernel.join(" | ")
        }
    )
}

fn rescan_controller() -> bool {
    sys::may_change_system() && rescan_controller_in(Path::new("/sys"))
}

pub fn probe(path: &Path) -> Probe {
    let Ok(mut f) = File::open(path) else {
        return Probe::none();
    };
    let size = f.seek(SeekFrom::End(0)).unwrap_or(0);
    if size < MIB {
        return Probe::none();
    }
    match classify(&mut f, size) {
        Ok((state, card, note)) => Probe {
            state,
            size,
            card,
            note,
        },
        Err(e) => Probe {
            state: SdState::Other,
            size,
            card: None,
            note: format!("could not read the card: {e}"),
        },
    }
}

fn read_at<R: Read + Seek>(r: &mut R, off: u64, buf: &mut [u8]) -> io::Result<()> {
    r.seek(SeekFrom::Start(off))?;
    r.read_exact(buf)
}

fn is_fat_vbr(s: &[u8]) -> bool {
    let bps = u16::from_le_bytes([s[11], s[12]]);
    (s[0] == 0xEB || s[0] == 0xE9)
        && matches!(bps, 512 | 1024 | 2048 | 4096)
        && (&s[0x36..0x39] == b"FAT" || &s[0x52..0x55] == b"FAT")
}

fn is_exfat_vbr(s: &[u8]) -> bool {
    &s[3..11] == b"EXFAT   "
}

/// Classifies a card from its first sectors and its (single) filesystem.
pub fn classify<R: Read + Seek>(
    r: &mut R,
    size: u64,
) -> io::Result<(SdState, Option<CardInfo>, String)> {
    let mut s0 = [0u8; 512];
    read_at(r, 0, &mut s0)?;

    if s0[510] != 0x55 || s0[511] != 0xAA {
        // No MBR and no filesystem at the start: blank only if the start is
        // all zeros or all erased (0xFF).
        let mut head = vec![0u8; MIB.min(size) as usize];
        read_at(r, 0, &mut head)?;
        if head.iter().all(|&b| b == 0) || head.iter().all(|&b| b == 0xFF) {
            return Ok((SdState::Blank, None, "no partitions".into()));
        }
        return Ok((SdState::Other, None, "unrecognised layout".into()));
    }

    // A filesystem without a partition table ("superfloppy").
    let (start, len) = if is_fat_vbr(&s0) || is_exfat_vbr(&s0) {
        (0, size)
    } else {
        let parts: Vec<(u8, u64, u64)> = (0..4)
            .map(|i| {
                let e = &s0[446 + i * 16..462 + i * 16];
                (
                    e[4],
                    u32::from_le_bytes(e[8..12].try_into().unwrap()) as u64 * 512,
                    u32::from_le_bytes(e[12..16].try_into().unwrap()) as u64 * 512,
                )
            })
            .filter(|p| p.0 != 0)
            .collect();
        match parts.as_slice() {
            [] => return Ok((SdState::Blank, None, "empty partition table".into())),
            [(0xEE, ..)] => return Ok((SdState::Other, None, "GPT disk".into())),
            [(0x01 | 0x04 | 0x06 | 0x07 | 0x0B | 0x0C | 0x0E, start, len)] => {
                if *start == 0 || start + len > size {
                    return Ok((SdState::Other, None, "partition outside the card".into()));
                }
                (*start, *len)
            }
            [_] => return Ok((SdState::Other, None, "one non-FAT partition".into())),
            _ => return Ok((SdState::Other, None, format!("{} partitions", parts.len()))),
        }
    };

    let mut vbr = [0u8; 512];
    read_at(r, start, &mut vbr)?;
    if is_exfat_vbr(&vbr) {
        return Ok(if exfat_is_empty(r, start, &vbr)? {
            (SdState::Blank, None, "empty exFAT card".into())
        } else {
            (SdState::Other, None, "exFAT card with files".into())
        });
    }
    if !is_fat_vbr(&vbr) {
        return Ok((SdState::Other, None, "unknown filesystem".into()));
    }
    fat_classify(r, start, len)
}

/// Files that operating systems add on their own when a card is inserted.
fn ignorable(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("System Volume Information")
}

/// Read-only view for `fatfs`, which wants a read-write stream.
struct ReadOnly<'a, R>(&'a mut R);

impl<R: Read> Read for ReadOnly<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}
impl<R: Seek> Seek for ReadOnly<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}
impl<R> Write for ReadOnly<'_, R> {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "read only"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn fat_classify<R: Read + Seek>(
    r: &mut R,
    start: u64,
    len: u64,
) -> io::Result<(SdState, Option<CardInfo>, String)> {
    let slice = fscommon::StreamSlice::new(ReadOnly(r), start, start + len)?;
    let fs = fatfs::FileSystem::new(slice, fatfs::FsOptions::new())?;
    let label = fs.volume_label();
    let root = fs.root_dir();
    if label.trim() == SD_LABEL {
        let card = root.open_file("card.json").ok().and_then(|mut f| {
            let mut b = Vec::new();
            f.read_to_end(&mut b).ok()?;
            serde_json::from_slice::<CardInfo>(&b).ok()
        });
        // slot.txt is what the firmware boots; it wins over card.json.
        let card = card.map(|mut c| {
            let ptr = root.open_file(sdcard::SLOT_FILE).ok().and_then(|mut f| {
                let mut b = Vec::new();
                f.read_to_end(&mut b).ok()?;
                sdcard::parse_pointer(&b)
            });
            if let Some(s) = ptr {
                c.main = s.to_string();
                c.image_version = c.slot_image(s).to_string();
            }
            c
        });
        let note = if card.is_none() {
            "DMRBOOT card from an older version".to_string()
        } else {
            String::new()
        };
        return Ok((SdState::Managed, card, note));
    }
    for e in root.iter() {
        let e = e?;
        let name = e.file_name();
        if name == "." || name == ".." || ignorable(&name) {
            continue;
        }
        let what = if label.trim().is_empty() || label.trim() == "NO NAME" {
            "FAT card with files".to_string()
        } else {
            format!("FAT card \"{}\" with files", label.trim())
        };
        return Ok((SdState::Other, None, what));
    }
    Ok((SdState::Blank, None, "empty FAT card".into()))
}

/// True when the exFAT root directory holds no files (bitmap, up-case table,
/// label and OS housekeeping folders only).
fn exfat_is_empty<R: Read + Seek>(r: &mut R, start: u64, vbr: &[u8]) -> io::Result<bool> {
    let bps_shift = vbr[0x6C] as u32;
    let spc_shift = vbr[0x6D] as u32;
    if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 {
        return Ok(false);
    }
    let heap = u32::from_le_bytes(vbr[0x58..0x5C].try_into().unwrap()) as u64;
    let root = u32::from_le_bytes(vbr[0x60..0x64].try_into().unwrap()) as u64;
    if root < 2 {
        return Ok(false);
    }
    let cluster = 1u64 << (bps_shift + spc_shift);
    let off = start + (heap << bps_shift) + (root - 2) * cluster;
    let mut dir = vec![0u8; cluster.min(MIB) as usize];
    read_at(r, off, &mut dir)?;
    let entries: Vec<&[u8; 32]> = dir.as_chunks::<32>().0.iter().collect();
    let mut i = 0;
    while i < entries.len() {
        let e = entries[i];
        match e[0] {
            0x00 => return Ok(true), // end of directory
            0x85 => {
                // File or folder: gather its name from the C1 entries.
                let secondary = e[1] as usize;
                let mut name = Vec::<u16>::new();
                for s in entries.iter().skip(i + 1).take(secondary) {
                    if s[0] == 0xC1 {
                        name.extend(
                            s[2..32]
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|c| u16::from_le_bytes(*c)),
                        );
                    }
                }
                let name = String::from_utf16_lossy(&name);
                let name = name.trim_end_matches('\0');
                if !ignorable(name) {
                    return Ok(false);
                }
                i += secondary + 1;
                continue;
            }
            _ => {} // bitmap, up-case, label, GUID, deleted entries
        }
        i += 1;
    }
    // Directory continues past what we read: assume it has content.
    Ok(false)
}

// ---------------- writing the card ----------------

/// Streams a gzip image onto the card and checks it. `progress` gets 0-100.
pub fn write_image<D: Read + Write + Seek>(
    dev: &mut D,
    dev_size: u64,
    gz: impl Read,
    raw_size: u64,
    raw_sha256: &str,
    drop_caches: impl Fn(),
    mut progress: impl FnMut(u8),
) -> Result<(), String> {
    if raw_size > dev_size {
        return Err(format!(
            "card too small: the image needs {} MB, the card has {} MB",
            raw_size.div_ceil(MIB),
            dev_size / MIB
        ));
    }
    if raw_size < 1024 {
        return Err("image too small".into());
    }
    let io = |e: io::Error| e.to_string();
    // 1. Clear sector 0, so an interrupted write reads as blank.
    dev.seek(SeekFrom::Start(0)).map_err(io)?;
    dev.write_all(&[0u8; 512]).map_err(io)?;
    dev.flush().map_err(io)?;

    // 2. Everything after sector 0, hashing as we go.
    let mut src = flate2::read::GzDecoder::new(gz);
    let mut head = [0u8; 512];
    src.read_exact(&mut head)
        .map_err(|e| format!("download: {e}"))?;
    let mut hash = Sha256::new();
    hash.update(head);
    dev.seek(SeekFrom::Start(512)).map_err(io)?;
    let mut buf = vec![0u8; 4 * MIB as usize];
    let mut done = 512u64;
    let mut last_pct = 0;
    loop {
        let n = src.read(&mut buf).map_err(|e| format!("download: {e}"))?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > raw_size {
            return Err("download larger than announced".into());
        }
        hash.update(&buf[..n]);
        dev.write_all(&buf[..n]).map_err(io)?;
        let pct = (done * 80 / raw_size) as u8;
        if pct != last_pct {
            last_pct = pct;
            progress(pct);
        }
    }
    dev.flush().map_err(io)?;
    if done != raw_size {
        return Err(format!("download ended early ({done} of {raw_size} bytes)"));
    }
    let got = hex::encode(hash.finalize());
    if !got.eq_ignore_ascii_case(raw_sha256) {
        return Err("download checksum mismatch".into());
    }

    // 3. Read it back from the card itself, not the page cache.
    drop_caches();
    let mut check = Sha256::new();
    check.update(head);
    dev.seek(SeekFrom::Start(512)).map_err(io)?;
    let mut left = raw_size - 512;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        dev.read_exact(&mut buf[..n])
            .map_err(|e| format!("read back: {e}"))?;
        check.update(&buf[..n]);
        left -= n as u64;
        progress(80 + ((raw_size - left) * 19 / raw_size) as u8);
    }
    if !hex::encode(check.finalize()).eq_ignore_ascii_case(raw_sha256) {
        return Err("the card did not read back what was written (worn or fake card?)".into());
    }

    // 4. Sector 0 last: from here on the card is valid.
    dev.seek(SeekFrom::Start(0)).map_err(io)?;
    dev.write_all(&head).map_err(io)?;
    dev.flush().map_err(io)?;
    drop_caches();
    let mut back = [0u8; 512];
    read_at(dev, 0, &mut back).map_err(io)?;
    if back != head {
        return Err("sector 0 did not read back".into());
    }
    progress(100);
    Ok(())
}

fn partition1(dev: &Path) -> String {
    let d = dev.to_string_lossy();
    if d.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{d}p1")
    } else {
        format!("{d}1")
    }
}

/// True when the card's boot partition is mounted (booted from SD).
fn boot_mounted(dev: &Path) -> bool {
    let p1 = partition1(dev);
    std::fs::read_to_string("/proc/mounts")
        .map(|m| m.lines().any(|l| l.split_whitespace().next() == Some(&p1)))
        .unwrap_or(false)
}

// ---------------- editing a DMRBOOT card in place ----------------

type CardFs<'a> = fatfs::FileSystem<fscommon::StreamSlice<&'a mut File>>;

/// Opens the card's FAT partition read-write and runs `f` on it.
fn with_fs<T>(path: &Path, f: impl FnOnce(&CardFs) -> Result<T, String>) -> Result<T, String> {
    let mut dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut mbr = [0u8; 512];
    read_at(&mut dev, 0, &mut mbr).map_err(|e| e.to_string())?;
    let e = &mbr[446..462];
    let start = u32::from_le_bytes(e[8..12].try_into().unwrap()) as u64 * 512;
    let len = u32::from_le_bytes(e[12..16].try_into().unwrap()) as u64 * 512;
    if mbr[510..512] != [0x55, 0xAA] || start == 0 || len == 0 {
        return Err("the card has no partition table".into());
    }
    let r = {
        let slice =
            fscommon::StreamSlice::new(&mut dev, start, start + len).map_err(|e| e.to_string())?;
        let fs = fatfs::FileSystem::new(slice, fatfs::FsOptions::new())
            .map_err(|e| format!("FAT: {e}"))?;
        let r = f(&fs);
        fs.unmount().map_err(|e| format!("FAT: {e}"))?;
        r
    };
    dev.sync_all().map_err(|e| e.to_string())?;
    r
}

/// Boot log the agent leaves on the card when the network did not come up.
pub const BOOT_LOG: &str = "dmrboot-log.txt";

/// Writes [`BOOT_LOG`] to the root of a DMRBOOT card. Only for cards this
/// system wrote, and not while the card's boot partition is mounted.
pub fn write_boot_log(data: &[u8]) -> Result<(), String> {
    let path = device_path();
    let p = probe(&path);
    if p.state != SdState::Managed {
        return Err("no DMRBOOT card in the slot".into());
    }
    if boot_mounted(&path) {
        return Err("the card is mounted".into());
    }
    with_fs(&path, |fs| put_file(fs, BOOT_LOG, data))
}

fn fat_err(e: io::Error) -> String {
    format!("card: {e}")
}

fn read_file(fs: &CardFs, rel: &str) -> Option<Vec<u8>> {
    let mut f = fs.root_dir().open_file(rel).ok()?;
    let mut b = Vec::new();
    f.read_to_end(&mut b).ok()?;
    Some(b)
}

/// Writes a file, creating folders. Same-length files are overwritten in
/// place (one sector for the slot pointers).
fn put_file(fs: &CardFs, rel: &str, data: &[u8]) -> Result<(), String> {
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    let Some((name, dirs)) = parts.split_last() else {
        return Ok(());
    };
    let mut dir = fs.root_dir();
    for d in dirs {
        dir = match dir.open_dir(d) {
            Ok(x) => x,
            Err(_) => dir.create_dir(d).map_err(fat_err)?,
        };
    }
    let mut f = dir.create_file(name).map_err(fat_err)?;
    let old_len = f.seek(SeekFrom::End(0)).map_err(fat_err)?;
    f.seek(SeekFrom::Start(0)).map_err(fat_err)?;
    f.write_all(data).map_err(fat_err)?;
    if old_len != data.len() as u64 {
        f.truncate().map_err(fat_err)?;
    }
    f.flush().map_err(fat_err)
}

/// Writes `files` whose content differs from what is on the card.
fn put_changed(fs: &CardFs, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    for (rel, data) in files {
        if read_file(fs, rel).as_deref() != Some(data.as_slice()) {
            put_file(fs, rel, data)?;
            if read_file(fs, rel).as_deref() != Some(data.as_slice()) {
                return Err(format!("SD settings readback failed: {rel}"));
            }
        }
    }
    Ok(())
}

fn remove_all<IO: fatfs::ReadWriteSeek>(dir: &fatfs::Dir<IO>, name: &str) -> Result<(), String> {
    let sub = dir.open_dir(name).map_err(fat_err)?;
    let names: Vec<(String, bool)> = sub
        .iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name() != "." && e.file_name() != "..")
        .map(|e| (e.file_name(), e.is_dir()))
        .collect();
    for (n, is_dir) in names {
        if is_dir {
            remove_all(&sub, &n)?;
        } else {
            sub.remove(&n).map_err(fat_err)?;
        }
    }
    dir.remove(name).map_err(fat_err)
}

fn write_card_json(fs: &CardFs, c: &CardInfo) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(c).map_err(|e| e.to_string())?;
    put_file(fs, "card.json", &json)
}

/// Makes `slot` the one that boots normally.
fn set_main(fs: &CardFs, slot: char) -> Result<(), String> {
    put_file(fs, sdcard::SLOT_FILE, &sdcard::slot_pointer(slot))?;
    put_file(
        fs,
        sdcard::TRYSLOT_FILE,
        &sdcard::slot_pointer(sdcard::other_slot(slot)),
    )
}

/// Replaces one slot's files with an image from a tar.gz whose first entry
/// is `SHA256SUMS`, then reads every file back from the card and checks it.
fn fill_slot(
    path: &Path,
    slot: char,
    tar_gz: impl Read,
    total: u64,
    real: bool,
    mut progress: impl FnMut(u8),
) -> Result<(), String> {
    let dir_name = sdcard::slot_dir(slot);
    let sums = with_fs(path, |fs| {
        let root = fs.root_dir();
        if root.open_dir(&dir_name).is_ok() {
            remove_all(&root, &dir_name)?;
        }
        let st = fs.stats().map_err(fat_err)?;
        let free = st.free_clusters() as u64 * st.cluster_size() as u64;
        if free < total + 4 * MIB {
            return Err(format!(
                "not enough room on the card for a second image ({} MB free, {} MB needed); use Rewrite whole card",
                free / MIB,
                (total + 4 * MIB).div_ceil(MIB)
            ));
        }
        root.create_dir(&dir_name).map_err(fat_err)?;
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(tar_gz));
        let mut entries = ar.entries().map_err(|e| format!("download: {e}"))?;
        let mut sums: Vec<(String, String)> = Vec::new();
        {
            let mut first = entries
                .next()
                .ok_or("empty download")?
                .map_err(|e| format!("download: {e}"))?;
            let mut text = String::new();
            first
                .read_to_string(&mut text)
                .map_err(|e| format!("download: {e}"))?;
            for l in text.lines() {
                if let Some((h, rel)) = l.split_once("  ") {
                    if h.len() == 64 && !rel.contains("..") && !rel.starts_with('/') {
                        sums.push((rel.to_string(), h.to_ascii_lowercase()));
                    }
                }
            }
            if sums.is_empty() {
                return Err("download has no checksums".into());
            }
        }
        let mut done = 0u64;
        let mut seen = 0;
        let mut buf = vec![0u8; MIB as usize];
        for e in entries {
            let mut e = e.map_err(|e| format!("download: {e}"))?;
            let rel = e
                .path()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .to_string();
            let Some((_, want)) = sums.iter().find(|(r, _)| *r == rel) else {
                return Err(format!("unexpected file {rel} in the download"));
            };
            let want = want.clone();
            let full = format!("{dir_name}/{rel}");
            put_file(fs, &full, &[])?;
            let mut f = fs.root_dir().open_file(&full).map_err(fat_err)?;
            let mut h = Sha256::new();
            loop {
                let n = e.read(&mut buf).map_err(|e| format!("download: {e}"))?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                f.write_all(&buf[..n]).map_err(fat_err)?;
                done += n as u64;
                progress((done * 70 / total.max(1)).min(70) as u8);
            }
            f.flush().map_err(fat_err)?;
            if hex::encode(h.finalize()) != want {
                return Err(format!("download checksum mismatch for {rel}"));
            }
            seen += 1;
        }
        if seen != sums.len() {
            return Err(format!(
                "download ended early ({seen} of {} files)",
                sums.len()
            ));
        }
        Ok(sums)
    })?;

    // Read back from the card itself.
    if real {
        let _ = dev_sync();
    }
    with_fs(path, |fs| {
        let mut buf = vec![0u8; MIB as usize];
        let mut done = 0u64;
        for (rel, want) in &sums {
            let mut f = fs
                .root_dir()
                .open_file(&format!("{dir_name}/{rel}"))
                .map_err(|e| format!("read back {rel}: {e}"))?;
            let mut h = Sha256::new();
            loop {
                let n = f
                    .read(&mut buf)
                    .map_err(|e| format!("read back {rel}: {e}"))?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                done += n as u64;
            }
            progress(70 + (done * 29 / total.max(1)).min(29) as u8);
            if &hex::encode(h.finalize()) != want {
                return Err(format!(
                    "{rel} did not read back what was written (worn or fake card?)"
                ));
            }
        }
        // The card's U-Boot checks the kernel and image against these before
        // it boots the slot. They were just read back from the card.
        let find = |name: &str| {
            sums.iter()
                .find(|(r, _)| r == name)
                .map(|(_, h)| h.as_str())
        };
        if let (Some(k), Some(i)) = (find(KERNEL), find(INITRAMFS)) {
            put_file(
                fs,
                &format!("{dir_name}/{}", sdcard::SUMS_FILE),
                sdcard::slot_sums(k, i).as_bytes(),
            )?;
            put_file(
                fs,
                &format!("{dir_name}/{}", sdcard::ATTEMPT_FILE),
                &sdcard::attempt_record(0),
            )?;
        } else {
            return Err("slot has no kernel or initramfs checksum".into());
        }
        Ok(())
    })
}

// ---------------- deciding what to do ----------------

/// A trial that has not been kept by now is abandoned (on top of the
/// settle time).
const TRIAL_GRACE: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq)]
pub enum Then {
    /// The image already ran fine (network boot): make it main now.
    Main,
    /// Boot it once from the spare slot; keep it only if it proves itself.
    Trial { tryboot: bool },
    /// Only a copy in the other slot (a backup); the main slot stays as it is.
    Mirror,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Nothing to do; the message says why.
    Idle(String),
    /// The whole card, with the running image in slot A.
    Full,
    /// Put `image` into `slot` (downloading it unless it is there already).
    Slot {
        slot: char,
        image: String,
        then: Then,
    },
    /// Only the settings files.
    Settings,
    /// The trial in `slot` worked: keep it.
    Commit { slot: char },
    /// The trial did not work out.
    Rollback {
        reason: String,
        reboot: bool,
        mark_failed: bool,
    },
}

pub struct Inputs {
    pub probe: Probe,
    pub booted_sd: bool,
    pub booted_slot: Option<char>,
    pub running: String,
    pub serial: String,
    pub revision: i64,
    pub policy: SdPolicy,
    /// Approved, settings from the server, and a policy received.
    pub from_server: bool,
    /// `Some(full)` for "Update SD card now" / "Rewrite whole card".
    pub forced: Option<bool>,
    /// Pi 4 or Pi 5 (firmware trial boot).
    pub tryboot_ok: bool,
    pub inserted_for: Duration,
    pub healthy_for: Option<Duration>,
    pub uptime: Duration,
    pub retry_in: Option<Duration>,
    /// No RF call in progress.
    pub quiet: bool,
}

/// "Write to slot A/B": the running image into `slot`, optionally making it
/// the main slot. Refuses anything that could leave the card unbootable.
pub fn slot_plan(i: &Inputs, slot: char, make_main: bool) -> Result<Plan, String> {
    let p = &i.probe;
    let c = match (p.state, p.card.as_ref()) {
        (SdState::None, _) => return Err("no SD card in the slot".into()),
        (SdState::Managed, Some(c)) if c.layout >= sdcard::LAYOUT_SLOTS && c.serial == i.serial => {
            c
        }
        _ => return Err(
            "this is not a two-slot DMRBOOT card written for this Pi; use Rewrite whole card first"
                .into(),
        ),
    };
    if !i.from_server {
        return Err("waiting for settings from the server".into());
    }
    if i.running.is_empty() || i.running == "dev" {
        return Err("development build; not writing".into());
    }
    if c.trial.is_some() {
        return Err("a trial of a new image is in progress; wait for it to finish".into());
    }
    if i.booted_sd && i.booted_slot == Some(slot) {
        return Err(format!(
            "slot {} is the one this Pi booted from; write the other slot",
            slot.to_ascii_uppercase()
        ));
    }
    Ok(Plan::Slot {
        slot,
        image: i.running.clone(),
        then: if make_main { Then::Main } else { Then::Mirror },
    })
}

pub fn plan(i: &Inputs) -> Plan {
    let p = &i.probe;
    let policy = &i.policy;
    let settle = Duration::from_secs(policy.settle_secs.max(60));

    // 1. A trial in progress decides everything else.
    if let (SdState::Managed, Some(c)) = (p.state, p.card.as_ref()) {
        if let Some(t) = c
            .trial
            .as_ref()
            .filter(|_| c.layout >= sdcard::LAYOUT_SLOTS)
        {
            let ts = if t.slot == "b" { 'b' } else { 'a' };
            if !i.booted_sd {
                return Plan::Rollback {
                    reason: "trial ended by a network boot".into(),
                    reboot: false,
                    mark_failed: false,
                };
            }
            if i.booted_slot != Some(ts) {
                return Plan::Rollback {
                    reason: format!(
                        "image {} did not start or was restarted; running {} again",
                        t.image, i.running
                    ),
                    reboot: false,
                    mark_failed: true,
                };
            }
            let over = i.uptime > settle + TRIAL_GRACE;
            return match i.healthy_for {
                Some(h) if h >= settle && i.from_server => Plan::Commit { slot: ts },
                _ if over && i.from_server => Plan::Rollback {
                    reason: format!(
                        "image {} did not keep every mode linked for {} min",
                        t.image,
                        mins(settle)
                    ),
                    reboot: true,
                    mark_failed: true,
                },
                _ => Plan::Idle(format!(
                    "Trying image {}: keeping it once every mode has been linked for {} min",
                    t.image,
                    mins(settle)
                )),
            };
        }
    }

    // 2. Cards we never write, and when not to write at all.
    match p.state {
        SdState::None => return Plan::Idle(String::new()),
        SdState::Blank | SdState::Managed => {}
        _ => return Plan::Idle(format!("Not written: {}", p.note)),
    }
    if !i.from_server {
        return Plan::Idle("Waiting for settings from the server".into());
    }
    if i.running.is_empty() || i.running == "dev" {
        return Plan::Idle("Development build; not writing".into());
    }
    let forced = i.forced.is_some();
    if !forced && !policy.write_blank && !policy.auto_update {
        return Plan::Idle("SD card writing is off for this Pi".into());
    }

    // 3. What the card needs.
    let (action, wanted) = match (p.state, p.card.as_ref()) {
        (SdState::Blank, _) => (Plan::Full, policy.write_blank),
        _ if i.forced == Some(true) => (Plan::Full, true),
        (_, Some(c)) if c.layout >= sdcard::LAYOUT_SLOTS && c.serial == i.serial => {
            let main = c.main_slot();
            let spare = sdcard::other_slot(main);
            let order_old =
                policy.uboot && !policy.boot_order.is_empty() && c.boot_order != policy.boot_order;
            let settings_old = c.revision != i.revision
                || c.password_included != policy.include_password
                || order_old;
            let target = policy.target_image.as_str();
            // A copy of the running image in the spare slot, once it is
            // settled, so the card holds a backup of what works.
            let mirror = |c: &CardInfo| -> Option<(Plan, bool)> {
                let ok = policy.mirror_spare
                    && c.slot_image(main) == i.running
                    && (!i.booted_sd || i.booted_slot == Some(main))
                    && c.slot_image(spare) != i.running;
                ok.then(|| {
                    (
                        Plan::Slot {
                            slot: spare,
                            image: i.running.clone(),
                            then: Then::Mirror,
                        },
                        policy.auto_update,
                    )
                })
            };
            if settings_old {
                (Plan::Settings, policy.auto_update)
            } else if !i.booted_sd {
                if c.slot_image(main) != i.running {
                    let slot = c.slot_with(&i.running).unwrap_or(spare);
                    (
                        Plan::Slot {
                            slot,
                            image: i.running.clone(),
                            then: Then::Main,
                        },
                        policy.auto_update,
                    )
                } else if let Some(m) = mirror(c) {
                    m
                } else {
                    return Plan::Idle("Up to date".into());
                }
            } else {
                let failed_before = c.failed.iter().any(|f| f == target);
                let newer = !target.is_empty() && target != i.running;
                let auto =
                    policy.auto_trial && policy.auto_update && i.tryboot_ok && !failed_before;
                if newer && (forced || auto) {
                    let slot = if i.booted_slot == Some(spare) {
                        main
                    } else {
                        spare
                    };
                    (
                        Plan::Slot {
                            slot,
                            image: target.to_string(),
                            then: Then::Trial {
                                tryboot: i.tryboot_ok,
                            },
                        },
                        true,
                    )
                } else if newer && failed_before {
                    return Plan::Idle(format!(
                        "Image {target} rolled back earlier; Update SD card now tries it again"
                    ));
                } else if newer && !i.tryboot_ok {
                    return Plan::Idle(format!(
                        "Image {target} is available; this Pi can't fall back on its own, so press Update SD card now to try it"
                    ));
                } else if newer {
                    return Plan::Idle(format!(
                        "Image {target} is available; automatic trials are off"
                    ));
                } else if let Some(m) = mirror(c) {
                    m
                } else {
                    return Plan::Idle("Up to date".into());
                }
            }
        }
        // Older single-image card, or another Pi's card.
        _ => (Plan::Full, policy.auto_update),
    };
    if !forced && !wanted {
        return Plan::Idle(match p.state {
            SdState::Blank => "Blank card; installing onto blank cards is off".into(),
            _ => "Older than this Pi; automatic updates are off".into(),
        });
    }

    // 4. Waits (skipped for "Update SD card now").
    if !forced {
        if let Some(r) = i.retry_in {
            return Plan::Idle(format!(
                "Last write failed; trying again in {} min",
                mins(r)
            ));
        }
        if i.inserted_for < INSERT_SETTLE {
            return Plan::Idle("Card just inserted; waiting a minute".into());
        }
        match i.healthy_for {
            _ if matches!(action, Plan::Settings) => {}
            Some(h) if h >= settle => {}
            h => {
                return Plan::Idle(format!(
                    "Waiting until every mode has been linked for {} min ({} min so far)",
                    mins(settle),
                    h.map(|h| h.as_secs() / 60).unwrap_or(0)
                ))
            }
        }
        if matches!(
            action,
            Plan::Slot {
                then: Then::Trial { .. },
                ..
            }
        ) && !i.quiet
        {
            return Plan::Idle("Waiting for a quiet channel before restarting".into());
        }
    }
    action
}

// ---------------- the provisioning thread ----------------

/// Every enabled mode linked, config from the server, nothing paused.
fn healthy(shared: &Shared) -> bool {
    let g = shared.lock();
    let Some(cfg) = g.config.as_ref() else {
        return false;
    };
    g.enrollment == Enrollment::Approved
        && g.config_source == ConfigSource::Server
        && !g.paused
        && g.maintenance.is_none()
        && cfg
            .enabled_modes()
            .iter()
            .all(|m| g.links.get(m).map(|l| l.0) == Some(LinkState::Linked))
}

/// No call started in the last two minutes that has not ended.
fn quiet(shared: &Shared) -> bool {
    let g = shared.lock();
    let n = now();
    !g.recent_calls
        .iter()
        .any(|c| c.outcome == "active" && n.saturating_sub(c.started_at) < 120)
}

fn mins(d: Duration) -> u64 {
    d.as_secs().div_ceil(60)
}

/// Where the card's U-Boot downloads from, when the card should start U-Boot
/// at all: the site allows it, the card holds an image, every image on it
/// has a `u-boot.bin` (the firmware looks for it in the slot) and the server
/// address is a plain-HTTP IPv4 one.
fn verify_slot(fs: &CardFs, slot: char) -> Result<(), String> {
    let dir = sdcard::slot_dir(slot);
    let sums =
        read_file(fs, &format!("{dir}/{}", sdcard::SUMS_FILE)).ok_or("missing slot checksums")?;
    let sums = std::str::from_utf8(&sums).map_err(|e| e.to_string())?;
    for (name, key) in [(KERNEL, "khash="), (INITRAMFS, "ihash=")] {
        let want = sums
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .ok_or("missing checksum")?;
        if want.len() != 64 {
            return Err("invalid checksum".into());
        }
        let mut f = fs
            .root_dir()
            .open_file(&format!("{dir}/{name}"))
            .map_err(fat_err)?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let n = f.read(&mut buf).map_err(fat_err)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        if hex::encode(h.finalize()) != want {
            return Err(format!("{name} checksum mismatch"));
        }
    }
    Ok(())
}

fn uboot_target(shared: &Shared, fs: &CardFs, c: &CardInfo) -> Option<(std::net::Ipv4Addr, u16)> {
    let url = {
        let g = shared.lock();
        if !g.sd_policy.as_ref().is_some_and(|p| p.uboot) {
            return None;
        }
        g.server_url.clone()
    };
    let used: Vec<char> = ['a', 'b']
        .into_iter()
        .filter(|s| !c.slot_image(*s).is_empty())
        .collect();
    if used.is_empty() {
        return None;
    }
    for s in used {
        let rel = format!("{}/{}", sdcard::slot_dir(s), sdcard::SLOT_UBOOT_FILE);
        if fs.root_dir().open_file(&rel).is_err() {
            return None;
        }
    }
    dmrboot_core::boot::http_target(&url)
}

/// The boot order the card has been given. Recorded even when the card
/// cannot use it (no U-Boot), so it is not rewritten over and over.
fn card_boot_order(shared: &Shared) -> String {
    shared
        .lock()
        .sd_policy
        .as_ref()
        .map(|p| p.boot_order.clone())
        .unwrap_or_default()
}

fn has_recovery(fs: &CardFs) -> bool {
    fs.root_dir()
        .open_file(&format!(
            "{}/{}",
            sdcard::RECOVERY_DIR,
            sdcard::SLOT_UBOOT_FILE
        ))
        .is_ok()
}

/// The settings files for this Pi, as they should be on its card.
fn settings_files(
    shared: &Shared,
    c: &CardInfo,
    include_password: bool,
    uboot: Option<(std::net::Ipv4Addr, u16)>,
    recovery: bool,
) -> Vec<(String, Vec<u8>)> {
    let g = shared.lock();
    let Some(cfg) = g.config.as_ref() else {
        return Vec::new();
    };
    let order = g
        .sd_policy
        .as_ref()
        .map(|p| p.boot_order.clone())
        .unwrap_or_default();
    let params = BootParams {
        serial: &g.id.serial,
        server_url: &g.server_url,
        source: BootSource::Sd,
        light: false,
        uboot: false,
    };
    let config = |trial| {
        if recovery && uboot.is_some() {
            sdcard::recovery_card_config_txt(Some(cfg), &params, trial)
        } else {
            sdcard::card_config_txt(Some(cfg), &params, trial, uboot.is_some())
        }
    };
    let mut out = vec![
        ("config.txt".to_string(), config(false).into_bytes()),
        ("tryboot.txt".to_string(), config(true).into_bytes()),
    ];
    if let Some(server) = uboot {
        out.push((
            sdcard::UBOOT_ENV_FILE.to_string(),
            sdcard::card_uboot_env(
                &sdcard::slot_cmdline(Some(cfg), &params, 'a'),
                &sdcard::slot_cmdline(Some(cfg), &params, 'b'),
                server,
                &sdcard::parse_boot_order(&order),
            )
            .into_bytes(),
        ));
    }
    for slot in ['a', 'b'] {
        if !c.slot_image(slot).is_empty() {
            out.push((
                format!("{}/cmdline.txt", sdcard::slot_dir(slot)),
                sdcard::slot_cmdline(Some(cfg), &params, slot).into_bytes(),
            ));
        }
    }
    let enroll = EnrollFile {
        server_url: g.server_url.clone(),
        enroll_key: g.enroll_key.clone(),
    };
    out.push((
        "enroll.json".into(),
        serde_json::to_vec_pretty(&enroll).unwrap_or_default(),
    ));
    let df = DeviceFile {
        serial: g.id.serial.clone(),
        revision: g.revision,
        config: if include_password {
            cfg.clone()
        } else {
            cfg.without_secrets()
        },
        ssh: g.ssh.clone(),
    };
    let data = serde_json::to_vec_pretty(&df).unwrap_or_default();
    out.push((
        "device-backup.sha256".into(),
        hex::encode(Sha256::digest(&data)).into_bytes(),
    ));
    out.push(("device-backup.json".into(), data.clone()));
    out.push(("device.json".into(), data));
    out
}

pub fn run(shared: Shared) {
    let path = device_path();
    let server = shared.lock().server_url.clone();
    if server.is_empty() {
        return;
    }
    let client = Client::with_timeout(&server, Duration::from_secs(1800));
    let started = Instant::now();
    let mut present_since: Option<(Instant, Probe)> = None;
    let mut healthy_since: Option<(Instant, u64)> = None;
    let mut failed_at: Option<Instant> = None;
    let mut last_write: Option<u64> = None;
    let mut last_note = String::new();
    let mut restarting = false;
    let mut confirmed = false;
    let mut last_check: Option<Instant> = None;
    let mut reliability = String::new();
    let mut repair_attempts = 0u8;
    let mut repair_slot: Option<char> = None;
    let mut last_rescan: Option<Instant> = None;
    let mut reported_missing = false;

    loop {
        if restarting {
            // Waiting for the restart we asked for (or a test harness).
            thread::sleep(Duration::from_secs(5));
            continue;
        }
        let (forced_cmd, slot_cmd, eeprom_cmd, scan_cmd) = {
            let mut g = shared.lock();
            (
                g.sd_request.take(),
                g.sd_slot_request.take(),
                g.sd_eeprom_request.take(),
                g.sd_scan_request.take(),
            )
        };
        let mut p = probe(&path);
        if let Some(id) = scan_cmd {
            let rescanned = rescan_controller();
            if rescanned {
                thread::sleep(Duration::from_secs(2));
            }
            p = probe(&path);
            last_rescan = Some(Instant::now());
            let msg = if p.state == SdState::None {
                format!(
                    "no card found ({}; rescan {})",
                    sd_diagnostics(),
                    if rescanned { "done" } else { "not possible" }
                )
            } else {
                format!("card found: {:?}, {} MB", p.state, p.size / MIB)
            };
            shared.agent_log(format!("SD card: scan: {msg}"));
            if id != 0 {
                shared.push_result(id, p.state != SdState::None, msg);
            }
        }
        // No card found and the Pi did not boot from one: look again from
        // time to time, so a card put in after boot is noticed.
        // (The image runs from RAM, so the card is free to re-initialise even
        // when the Pi booted from it.)
        if p.state == SdState::None && last_rescan.is_none_or(|t| t.elapsed() >= RESCAN_EVERY) {
            last_rescan = Some(Instant::now());
            let rescanned = rescan_controller();
            if rescanned {
                thread::sleep(Duration::from_secs(2));
                p = probe(&path);
            }
            if p.state != SdState::None {
                shared.agent_log("SD card: found after rescanning the card slot");
            } else if !reported_missing {
                // Once: what the kernel knows about the SD controller.
                reported_missing = true;
                shared.agent_log(format!(
                    "SD card: not found ({}; rescan {})",
                    sd_diagnostics(),
                    if rescanned { "done" } else { "not possible" }
                ));
            }
        }
        if let Some((id, sums)) = eeprom_cmd {
            match stage_eeprom(&shared, &client, &path, &p, &sums) {
                Ok(msg) => {
                    shared.agent_log(format!("EEPROM update: {msg}"));
                    shared.push_result(id, true, msg);
                }
                Err(e) => {
                    shared.agent_log(format!("EEPROM update refused: {e}"));
                    shared.push_result(id, false, e);
                }
            }
            continue;
        }

        let same = present_since.as_ref().is_some_and(|(_, prev)| {
            prev.state == p.state && prev.size == p.size && prev.card == p.card
        });
        if !same {
            present_since = (p.state != SdState::None).then(|| (Instant::now(), p.clone()));
            failed_at = None;
            last_check = None;
            repair_attempts = 0;
            repair_slot = None;
        }
        let gen = shared.lock().generation;
        healthy_since = match (healthy(&shared), healthy_since) {
            (true, Some((t, g))) if g == gen => Some((t, g)),
            (true, _) => Some((Instant::now(), gen)),
            (false, _) => None,
        };

        let inputs = {
            let g = shared.lock();
            Inputs {
                probe: p.clone(),
                booted_sd: g.id.boot_source == BootSource::Sd,
                booted_slot: g.id.boot_slot,
                running: g.id.image_version.clone(),
                serial: g.id.serial.clone(),
                revision: g.revision,
                policy: g.sd_policy.clone().unwrap_or_default(),
                from_server: g.enrollment == Enrollment::Approved
                    && g.config_source == ConfigSource::Server
                    && g.sd_policy.is_some(),
                forced: forced_cmd.map(|(_, full)| full),
                tryboot_ok: matches!(
                    PiModel::from_model_string(&g.id.model),
                    PiModel::Pi4 | PiModel::Pi5
                ),
                inserted_for: present_since
                    .as_ref()
                    .map(|(t, _)| t.elapsed())
                    .unwrap_or_default(),
                healthy_for: healthy_since.map(|(t, _)| t.elapsed()),
                uptime: started.elapsed(),
                retry_in: failed_at
                    .map(|t| t.elapsed())
                    .filter(|e| *e < RETRY_AFTER)
                    .map(|e| RETRY_AFTER - e),
                quiet: true,
            }
        };
        let inputs = Inputs {
            quiet: quiet(&shared),
            ..inputs
        };
        let booted_slot = inputs
            .booted_slot
            .map(|c| c.to_string())
            .unwrap_or_default();
        // Confirmation is independent of server/master availability. The agent
        // and supervisor must have run, but an offline master is not a boot failure.
        let local_ready = {
            let g = shared.lock();
            g.config.as_ref().is_some_and(|cfg| {
                cfg.enabled_modes().iter().all(|m| {
                    g.links
                        .get(m)
                        .is_some_and(|(link, _)| *link != LinkState::Starting)
                })
            })
        };
        if !confirmed
            && local_ready
            && started.elapsed() >= Duration::from_secs(120)
            && inputs.booted_sd
            && p.state == SdState::Managed
        {
            if let Some(slot) = inputs.booted_slot {
                let result = card_session(&shared, &path, || {
                    with_fs(&path, |fs| {
                        let file = format!("{}/{}", sdcard::slot_dir(slot), sdcard::ATTEMPT_FILE);
                        if has_recovery(fs) || read_file(fs, &file).is_some() {
                            put_file(fs, &file, &sdcard::attempt_record(0))?;
                            if read_file(fs, &file).as_deref()
                                != Some(&sdcard::attempt_record(0)[..])
                            {
                                return Err("boot confirmation readback failed".into());
                            }
                        }
                        Ok(())
                    })
                });
                match result {
                    Ok(()) => {
                        confirmed = true;
                        shared.agent_log("SD boot confirmed");
                    }
                    Err(e) => {
                        reliability = format!("boot confirmation failed: {e}");
                    }
                }
            }
        }
        let mut plan = plan(&inputs);
        // Integrity scan only recognized cards belonging to this device. Never
        // reformat an unreadable/foreign card. Repair is limited to an inactive slot.
        if p.state == SdState::Managed
            && inputs.inserted_for >= INSERT_SETTLE
            && inputs.uptime >= Duration::from_secs(120)
            && p.card
                .as_ref()
                .is_some_and(|c| c.serial == inputs.serial && c.trial.is_none())
            && last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(86400))
        {
            last_check = Some(Instant::now());
            if let Some(c) = p.card.as_ref() {
                let check = card_session(&shared, &path, || {
                    with_fs(&path, |fs| {
                        let mut bad = Vec::new();
                        for slot in ['a', 'b'] {
                            if !c.slot_image(slot).is_empty() {
                                if let Err(e) = verify_slot(fs, slot) {
                                    bad.push((slot, e));
                                } else if inputs.booted_slot != Some(slot) {
                                    let file = format!(
                                        "{}/{}",
                                        sdcard::slot_dir(slot),
                                        sdcard::ATTEMPT_FILE
                                    );
                                    if let Some(data) = read_file(fs, &file) {
                                        if sdcard::parse_attempt(&data)
                                            .is_none_or(|n| n >= sdcard::MAX_ATTEMPTS)
                                        {
                                            bad.push((
                                                slot,
                                                "boot attempt limit or corrupt state".into(),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        Ok(bad)
                    })
                });
                match check {
                    Ok(bad) if !bad.is_empty() => {
                        reliability = format!(
                            "SD corruption or boot failure: {}",
                            bad.iter()
                                .map(|(s, e)| format!("slot {s}: {e}"))
                                .collect::<Vec<_>>()
                                .join("; ")
                        );
                        repair_slot = bad
                            .iter()
                            .map(|(s, _)| *s)
                            .find(|s| inputs.booted_slot != Some(*s));
                    }
                    Ok(_) => {
                        if reliability.starts_with("SD corruption") {
                            reliability = "SD integrity restored".into();
                        }
                        repair_slot = None;
                    }
                    Err(e) => {
                        reliability = format!("SD integrity check failed: {e}");
                        repair_slot = None;
                    }
                }
            }
        }
        if p.state == SdState::Other && p.note.contains("could not read") {
            reliability = format!("SD card read failure: {}", p.note);
        }
        let mut repairing = false;
        if forced_cmd.is_none()
            && slot_cmd.is_none()
            && inputs.from_server
            && inputs.policy.auto_update
            && inputs
                .healthy_for
                .is_some_and(|h| h >= Duration::from_secs(inputs.policy.settle_secs.max(60)))
            && inputs.retry_in.is_none()
            && repair_attempts < 3
            && inputs.running != "dev"
            && !inputs.running.is_empty()
        {
            if let Some(slot) = repair_slot {
                if inputs.booted_slot != Some(slot) {
                    plan = Plan::Slot {
                        slot,
                        image: inputs.running.clone(),
                        then: Then::Mirror,
                    };
                    repairing = true;
                    repair_attempts += 1;
                }
            }
        }
        let mut slot_refused: Option<String> = None;
        if let Some((_, slot, make_main)) = slot_cmd {
            match slot_plan(&inputs, slot, make_main) {
                Ok(pl) => plan = pl,
                Err(e) => {
                    slot_refused = Some(e);
                    plan = Plan::Idle(String::new());
                }
            }
        }
        let reply = |ok: bool, msg: &str| {
            if let Some((id, _)) = forced_cmd {
                shared.push_result(id, ok, msg.to_string());
            }
            if let Some((id, _, _)) = slot_cmd {
                shared.push_result(id, ok, msg.to_string());
            }
        };

        let status = |state: SdState,
                      probe: &Probe,
                      msg: &str,
                      progress: Option<u8>,
                      last_write: Option<u64>| {
            shared.lock().sd = SdStatus {
                state,
                size_bytes: probe.size,
                card: probe.card.clone(),
                message: msg.to_string(),
                last_write,
                progress_pct: progress,
                booted_slot: booted_slot.clone(),
                reliability: reliability.clone(),
            };
        };

        let outcome: Result<String, String> = match &plan {
            Plan::Idle(msg) => {
                if let Some(e) = &slot_refused {
                    reply(false, e);
                }
                if forced_cmd.is_some() {
                    let ok = msg == "Up to date";
                    reply(
                        ok,
                        if msg.is_empty() {
                            "no SD card in the slot"
                        } else {
                            msg
                        },
                    );
                }
                let trying = p.card.as_ref().is_some_and(|c| c.trial.is_some());
                let state = if trying {
                    SdState::Trying
                } else if failed_at.is_some() && p.state == SdState::Managed {
                    SdState::Failed
                } else {
                    p.state
                };
                status(state, &p, msg, None, last_write);
                if *msg != last_note && !msg.is_empty() && p.state != SdState::Other {
                    shared.agent_log(format!("SD card: {msg}"));
                }
                last_note = msg.clone();
                Ok(String::new())
            }
            Plan::Full => {
                let image = inputs.running.clone();
                shared.agent_log(format!(
                    "SD card: writing the whole card with image {image} rev {} ({} MB)",
                    inputs.revision,
                    p.size / MIB
                ));
                status(SdState::Writing, &p, "Writing", Some(0), last_write);
                write_card(&shared, &client, &path, &p, &inputs.serial, &image)
                    .map(|()| format!("Whole card written with image {image} and verified"))
            }
            Plan::Slot { slot, image, then } => {
                status(SdState::Writing, &p, "Writing", Some(0), last_write);
                write_slot(&shared, &client, &path, &p, *slot, image, then, repairing).map(|restart| {
                    if restart {
                        restarting = true;
                    }
                    match then {
                        Then::Main => format!(
                            "Image {image} written to slot {} and made main; the previous image stays in the other slot",
                            slot.to_ascii_uppercase()
                        ),
                        Then::Trial { .. } => format!(
                            "Image {image} written to slot {}; restarting to try it",
                            slot.to_ascii_uppercase()
                        ),
                        Then::Mirror => format!(
                            "Image {image} copied to slot {} as a backup",
                            slot.to_ascii_uppercase()
                        ),
                    }
                })
            }
            Plan::Settings => {
                let c = p.card.clone().unwrap_or_default();
                card_session(&shared, &path, || {
                    with_fs(&path, |fs| {
                        let mut c = c.clone();
                        let uboot = uboot_target(&shared, fs, &c);
                        put_changed(
                            fs,
                            &settings_files(
                                &shared,
                                &c,
                                inputs.policy.include_password,
                                uboot,
                                has_recovery(fs),
                            ),
                        )?;
                        c.revision = inputs.revision;
                        c.password_included = inputs.policy.include_password;
                        c.boot_order = card_boot_order(&shared);
                        write_card_json(fs, &c)
                    })
                })
                .map(|()| format!("Settings rev {} written", inputs.revision))
            }
            Plan::Commit { slot } => {
                let mut c = p.card.clone().unwrap_or_default();
                let old = c.slot_image(sdcard::other_slot(*slot)).to_string();
                card_session(&shared, &path, || {
                    with_fs(&path, |fs| {
                        set_main(fs, *slot)?;
                        c.main = slot.to_string();
                        c.image_version = c.slot_image(*slot).to_string();
                        let kept = c.image_version.clone();
                        c.failed.retain(|f| *f != kept);
                        c.trial = None;
                        write_card_json(fs, &c)
                    })
                })
                .map(|()| {
                    format!(
                        "Kept image {} from slot {}; {old} stays in the other slot",
                        inputs.running,
                        slot.to_ascii_uppercase()
                    )
                })
            }
            Plan::Rollback {
                reason,
                reboot,
                mark_failed,
            } => {
                let mut c = p.card.clone().unwrap_or_default();
                let res = card_session(&shared, &path, || {
                    with_fs(&path, |fs| {
                        if let Some(t) = c.trial.take() {
                            if *mark_failed && !c.failed.contains(&t.image) {
                                c.failed.push(t.image.clone());
                            }
                            // A Pi 3B+ trial switched the main slot; switch back.
                            if t.slot == c.main {
                                let back = sdcard::other_slot(c.main_slot());
                                set_main(fs, back)?;
                                c.main = back.to_string();
                                c.image_version = c.slot_image(back).to_string();
                            }
                        }
                        write_card_json(fs, &c)
                    })
                });
                if res.is_ok() && *reboot {
                    shared.agent_log(format!("SD card: {reason}; restarting into the main slot"));
                    if let Err(e) = sys::reboot(false) {
                        shared.agent_log(format!("SD card: {e}"));
                    }
                    restarting = true;
                }
                res.map(|()| format!("Rolled back: {reason}"))
            }
        };

        if !matches!(plan, Plan::Idle(_)) {
            let after = probe(&path);
            let repair_ok = outcome.is_ok();
            match outcome {
                Ok(msg) => {
                    if !matches!(plan, Plan::Rollback { .. }) {
                        last_write = Some(now());
                    }
                    failed_at = None;
                    shared.agent_log(format!("SD card: {msg}"));
                    let st = if after.card.as_ref().is_some_and(|c| c.trial.is_some()) {
                        SdState::Trying
                    } else {
                        after.state
                    };
                    status(st, &after, &msg, None, last_write);
                    reply(true, &msg);
                }
                Err(e) => {
                    failed_at = Some(Instant::now());
                    shared.agent_log(format!("SD card write failed: {e}"));
                    status(SdState::Failed, &after, &e, None, last_write);
                    reply(false, &format!("SD card write failed: {e}"));
                }
            }
            if repairing {
                reliability = if repair_ok {
                    repair_slot = None;
                    last_check = None;
                    "SD card repair successful".into()
                } else if repair_attempts >= 3 {
                    "SD card repair failed repeatedly; replacement required".into()
                } else {
                    format!("SD card repair failed (attempt {repair_attempts})")
                };
                shared.lock().sd.reliability = reliability.clone();
            }
            present_since = Some((Instant::now() - INSERT_SETTLE, after));
            last_note.clear();
        }

        // Sleep, but wake straight away for "Update SD card now".
        let until = Instant::now() + POLL;
        while Instant::now() < until && {
            let g = shared.lock();
            g.sd_request.is_none()
                && g.sd_slot_request.is_none()
                && g.sd_eeprom_request.is_none()
                && g.sd_scan_request.is_none()
        } {
            thread::sleep(Duration::from_millis(500));
        }
    }
}

/// Size of an unsigned bootloader image for these models (a Pi 4 has a
/// 512 KiB EEPROM, a Pi 5 a 2 MiB one).
fn eeprom_image_size(model: PiModel) -> Option<usize> {
    match model {
        PiModel::Pi4 => Some(512 * 1024),
        PiModel::Pi5 => Some(2 * 1024 * 1024),
        _ => None,
    }
}

/// Puts the staged bootloader update on the card's boot partition: the
/// image and its signature first, `recovery.bin` last, so a cut-off write
/// never leaves a recovery.bin without its image. The bootloader applies
/// the update on the next boot. Nothing is flashed or rebooted here.
fn stage_eeprom(
    shared: &Shared,
    client: &Client,
    path: &Path,
    p: &Probe,
    sums: &[String; 3],
) -> Result<String, String> {
    let (serial, mac, model) = {
        let g = shared.lock();
        (g.id.serial.clone(), g.id.mac.clone(), g.id.model.clone())
    };
    let model = PiModel::from_model_string(&model);
    let want = eeprom_image_size(model).ok_or("remote EEPROM update is for Pi 4 and Pi 5 only")?;
    if p.state != SdState::Managed || p.card.is_none() {
        return Err(
            "needs this Pi's DMRBOOT SD card in the slot; a Pi without one cannot be updated this way"
                .into(),
        );
    }
    let names = ["recovery.bin", "pieeprom.upd", "pieeprom.sig"];
    let mut files: Vec<(&str, Vec<u8>)> = Vec::new();
    for (name, sum) in names.iter().zip(sums.iter()) {
        let data = client.eeprom_file(&serial, &mac, name)?;
        if hex::encode(Sha256::digest(&data)) != *sum {
            return Err(format!("{name} does not match the server's checksum"));
        }
        files.push((name, data));
    }
    if files[1].1.len() != want {
        return Err(format!(
            "pieeprom.upd is {} bytes, expected {want} for this model",
            files[1].1.len()
        ));
    }
    if files[0].1.is_empty() || files[0].1.len() > 4 * 1024 * 1024 {
        return Err("recovery.bin has an unusual size".into());
    }
    // Image and signature, then recovery.bin.
    let order = [1usize, 2, 0];
    card_session(shared, path, || {
        with_fs(path, |fs| {
            for i in order {
                let (name, data) = &files[i];
                put_file(fs, name, data)?;
                if read_file(fs, name).as_deref() != Some(data.as_slice()) {
                    return Err(format!("{name}: readback from the card failed"));
                }
            }
            Ok(())
        })
    })?;
    Ok("update files are on the SD card; use Reboot Pi to apply them (keep the power on until the Pi is back)".into())
}

/// Held while the card is unmounted or written.
pub fn card_lock() -> std::sync::MutexGuard<'static, ()> {
    static CARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    CARD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` with the card's boot partition unmounted (when the Pi booted
/// from it), mounting it read-only again afterwards.
fn card_session<T>(
    shared: &Shared,
    path: &Path,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _card = card_lock();
    let real = sys::may_change_system() && path.starts_with("/dev");
    let mounted = real && boot_mounted(path);
    if mounted {
        sys::run("umount", &["/boot"])?;
    }
    let r = f();
    if mounted {
        let p1 = partition1(path);
        if let Err(e) = sys::run("mount", &["-t", "vfat", "-o", "ro,noatime", &p1, "/boot"]) {
            shared.agent_log(format!(
                "SD card: could not mount the boot partition again: {e}"
            ));
        }
    }
    r
}

/// Fills `slot` with `image` and makes it main or starts a trial. Returns
/// true when a restart was requested.
#[allow(clippy::too_many_arguments)]
fn write_slot(
    shared: &Shared,
    client: &Client,
    path: &Path,
    p: &Probe,
    slot: char,
    image: &str,
    then: &Then,
    force_download: bool,
) -> Result<bool, String> {
    let mut c = p.card.clone().ok_or("no card.json")?;
    let (serial, mac, revision, include_password) = {
        let g = shared.lock();
        (
            g.id.serial.clone(),
            g.id.mac.clone(),
            g.revision,
            g.sd_policy.as_ref().is_some_and(|p| p.include_password),
        )
    };
    let real = sys::may_change_system() && path.starts_with("/dev");
    let need_download = force_download || c.slot_image(slot) != image;
    let download = if need_download {
        shared.agent_log(format!(
            "SD card: downloading image {image} for slot {}",
            slot.to_ascii_uppercase()
        ));
        Some(client.sd_slot(&serial, &mac, image)?)
    } else {
        None
    };
    card_session(shared, path, || {
        if let Some((total, body)) = download {
            // Mark the slot empty first, so a cut-off write is never trusted.
            c.set_slot_image(slot, "");
            with_fs(path, |fs| write_card_json(fs, &c))?;
            let sh = shared.clone();
            fill_slot(path, slot, body, total, real, move |pct| {
                sh.lock().sd.progress_pct = Some(pct)
            })?;
            c.set_slot_image(slot, image);
        }
        with_fs(path, |fs| {
            let uboot = uboot_target(shared, fs, &c);
            put_changed(
                fs,
                &settings_files(shared, &c, include_password, uboot, has_recovery(fs)),
            )?;
            c.revision = revision;
            c.password_included = include_password;
            c.boot_order = card_boot_order(shared);
            match then {
                Then::Main => {
                    set_main(fs, slot)?;
                    c.main = slot.to_string();
                    c.image_version = image.to_string();
                }
                Then::Mirror => {}
                Then::Trial { tryboot } => {
                    c.trial = Some(SdTrial {
                        slot: slot.to_string(),
                        image: image.to_string(),
                        started_at: now() as i64,
                    });
                    if *tryboot {
                        // tryboot.txt boots tryslot.txt, which must be this slot.
                        put_file(fs, sdcard::TRYSLOT_FILE, &sdcard::slot_pointer(slot))?;
                    } else {
                        // Pi 3B+: switch the main slot; the agent switches it
                        // back if the image does not prove itself.
                        put_file(fs, sdcard::SLOT_FILE, &sdcard::slot_pointer(slot))?;
                        c.main = slot.to_string();
                    }
                }
            }
            write_card_json(fs, &c)
        })
    })?;
    if let Then::Trial { tryboot } = then {
        shared.agent_log(format!(
            "SD card: restarting to try image {image} from slot {}",
            slot.to_ascii_uppercase()
        ));
        if let Err(e) = sys::reboot(*tryboot) {
            shared.agent_log(format!("SD card: {e}"));
        }
        return Ok(true);
    }
    Ok(false)
}

fn write_card(
    shared: &Shared,
    client: &Client,
    path: &Path,
    p: &Probe,
    serial: &str,
    image: &str,
) -> Result<(), String> {
    let mac = shared.lock().id.mac.clone();
    let (raw_size, sha, body) = client.sd_image(serial, &mac, image)?;
    let real = sys::may_change_system() && path.starts_with("/dev");
    let r = card_session(shared, path, || {
        let mut dev = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        let sh = shared.clone();
        write_image(
            &mut dev,
            p.size,
            body,
            raw_size,
            &sha,
            || {
                if real {
                    let _ = dev_sync();
                }
            },
            move |pct| sh.lock().sd.progress_pct = Some(pct),
        )?;
        dev.sync_all().map_err(|e| e.to_string())?;
        if real {
            let _ = sys::run("blockdev", &["--rereadpt", &path.to_string_lossy()]);
        }
        // The new image must not lose what was chosen on this Pi's own pages.
        if let Some(data) = crate::camsetup::saved_bytes() {
            with_fs(path, |fs| put_file(fs, crate::camsetup::FILE, &data))?;
        }
        if let Some(data) = crate::meshsetup::saved_bytes() {
            with_fs(path, |fs| put_file(fs, crate::meshsetup::FILE, &data))?;
        }
        Ok(())
    });
    r
}

/// Flushes and drops the page cache so the read-back comes from the card.
fn dev_sync() -> io::Result<()> {
    std::fs::write("/proc/sys/vm/drop_caches", "1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn mbr(entries: &[(u8, u32, u32)]) -> Vec<u8> {
        let mut m = vec![0u8; 512];
        for (i, (t, s, n)) in entries.iter().enumerate() {
            let e = &mut m[446 + i * 16..462 + i * 16];
            e[4] = *t;
            e[8..12].copy_from_slice(&s.to_le_bytes());
            e[12..16].copy_from_slice(&n.to_le_bytes());
        }
        m[510] = 0x55;
        m[511] = 0xAA;
        m
    }

    /// A card with one FAT32 partition, optional label and files.
    fn fat_card(label: &[u8; 11], files: &[(&str, &[u8])]) -> Vec<u8> {
        let size = 72 * MIB;
        let mut img = vec![0u8; size as usize];
        img[..512].copy_from_slice(&mbr(&[(0x0C, 2048, ((size - MIB) / 512) as u32)]));
        let mut c = Cursor::new(img);
        {
            let mut slice = fscommon::StreamSlice::new(&mut c, MIB, size).unwrap();
            fatfs::format_volume(
                &mut slice,
                fatfs::FormatVolumeOptions::new()
                    .fat_type(fatfs::FatType::Fat32)
                    .volume_label(*label),
            )
            .unwrap();
        }
        {
            let slice = fscommon::StreamSlice::new(&mut c, MIB, size).unwrap();
            let fs = fatfs::FileSystem::new(slice, fatfs::FsOptions::new()).unwrap();
            for (name, data) in files {
                let mut f = fs.root_dir().create_file(name).unwrap();
                f.write_all(data).unwrap();
            }
            drop(fs);
        }
        c.into_inner()
    }

    fn class(img: Vec<u8>) -> (SdState, Option<CardInfo>) {
        let size = img.len() as u64;
        let (s, c, _) = classify(&mut Cursor::new(img), size).unwrap();
        (s, c)
    }

    #[test]
    fn zeros_and_empty_tables_are_blank() {
        assert_eq!(class(vec![0u8; 2 * MIB as usize]).0, SdState::Blank);
        assert_eq!(class(vec![0xFFu8; 2 * MIB as usize]).0, SdState::Blank);
        let mut img = vec![0u8; 2 * MIB as usize];
        img[..512].copy_from_slice(&mbr(&[]));
        assert_eq!(class(img).0, SdState::Blank);
        let mut junk = vec![0u8; 2 * MIB as usize];
        junk[1000] = 7;
        assert_eq!(class(junk).0, SdState::Other);
    }

    #[test]
    fn shop_fresh_fat_card_is_blank() {
        assert_eq!(class(fat_card(b"NO NAME    ", &[])).0, SdState::Blank);
        // Folders Windows and macOS add on their own do not count.
        assert_eq!(
            class(fat_card(b"NO NAME    ", &[(".fseventsd", b"x")])).0,
            SdState::Blank
        );
    }

    #[test]
    fn cards_with_files_are_never_written() {
        assert_eq!(
            class(fat_card(b"NO NAME    ", &[("photo.jpg", b"x")])).0,
            SdState::Other
        );
        // The Pi 3B+ network-boot card.
        assert_eq!(
            class(fat_card(b"DMRNETBOOT ", &[("bootcode.bin", b"x")])).0,
            SdState::Other
        );
        // Pi-Star / Raspberry Pi OS: two partitions.
        let mut img = vec![0u8; 4 * MIB as usize];
        img[..512].copy_from_slice(&mbr(&[(0x0C, 2048, 2048), (0x83, 4096, 2048)]));
        assert_eq!(class(img).0, SdState::Other);
        // GPT.
        let mut img = vec![0u8; 2 * MIB as usize];
        img[..512].copy_from_slice(&mbr(&[(0xEE, 1, 4095)]));
        assert_eq!(class(img).0, SdState::Other);
    }

    #[test]
    fn dmrboot_card_is_managed_with_card_info() {
        let info = CardInfo {
            serial: "1234abcd".into(),
            image_version: "2026.12.1".into(),
            revision: 7,
            built_at: 1,
            password_included: false,
            ..Default::default()
        };
        let json = serde_json::to_vec(&info).unwrap();
        let (s, c) = class(fat_card(b"DMRBOOT    ", &[("card.json", &json)]));
        assert_eq!(s, SdState::Managed);
        assert_eq!(c, Some(info));
        // Older DMRBOOT card without card.json: still ours, needs an update.
        let (s, c) = class(fat_card(b"DMRBOOT    ", &[("kernel8.img", b"x")]));
        assert_eq!(s, SdState::Managed);
        assert!(c.is_none());
    }

    fn exfat_card(names: &[&str]) -> Vec<u8> {
        let size = 4 * MIB as usize;
        let mut img = vec![0u8; size];
        img[..512].copy_from_slice(&mbr(&[(0x07, 2048, 6144)]));
        let v = &mut img[MIB as usize..MIB as usize + 512];
        v[0] = 0xEB;
        v[1] = 0x76;
        v[2] = 0x90;
        v[3..11].copy_from_slice(b"EXFAT   ");
        v[0x58..0x5C].copy_from_slice(&64u32.to_le_bytes()); // heap at sector 64
        v[0x60..0x64].copy_from_slice(&4u32.to_le_bytes()); // root = cluster 4
        v[0x6C] = 9; // 512-byte sectors
        v[0x6D] = 3; // 8 sectors per cluster (4 KiB)
        v[510] = 0x55;
        v[511] = 0xAA;
        let root = MIB as usize + 64 * 512 + 2 * 4096;
        let mut at = root;
        img[at] = 0x83; // label
        at += 32;
        img[at] = 0x81; // bitmap
        at += 32;
        img[at] = 0x82; // up-case
        at += 32;
        for n in names {
            let u: Vec<u16> = n.encode_utf16().collect();
            let chunks: Vec<&[u16]> = u.chunks(15).collect();
            img[at] = 0x85;
            img[at + 1] = 1 + chunks.len() as u8;
            at += 32;
            img[at] = 0xC0;
            img[at + 3] = u.len() as u8;
            at += 32;
            for ch in chunks {
                img[at] = 0xC1;
                for (i, c) in ch.iter().enumerate() {
                    img[at + 2 + i * 2..at + 4 + i * 2].copy_from_slice(&c.to_le_bytes());
                }
                at += 32;
            }
        }
        img
    }

    #[test]
    fn exfat_cards() {
        assert_eq!(class(exfat_card(&[])).0, SdState::Blank);
        assert_eq!(
            class(exfat_card(&["System Volume Information"])).0,
            SdState::Blank
        );
        assert_eq!(
            class(exfat_card(&["System Volume Information", "holiday.mp4"])).0,
            SdState::Other
        );
    }

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn write_and_verify() {
        let image: Vec<u8> = (0..3 * MIB as usize).map(|i| (i * 7 % 251) as u8).collect();
        let sha = hex::encode(Sha256::digest(&image));
        let mut dev = Cursor::new(vec![0xAAu8; 8 * MIB as usize]);
        let mut last = 0;
        write_image(
            &mut dev,
            8 * MIB,
            &gz(&image)[..],
            image.len() as u64,
            &sha,
            || {},
            |p| last = p,
        )
        .unwrap();
        assert_eq!(last, 100);
        assert_eq!(&dev.get_ref()[..image.len()], &image[..]);
    }

    #[test]
    fn bad_download_leaves_sector0_clear() {
        let image: Vec<u8> = (0..2 * MIB as usize).map(|i| (i % 13) as u8 + 1).collect();
        let mut dev = Cursor::new(vec![0x55u8; 4 * MIB as usize]);
        let err = write_image(
            &mut dev,
            4 * MIB,
            &gz(&image)[..],
            image.len() as u64,
            &"0".repeat(64),
            || {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        assert!(dev.get_ref()[..512].iter().all(|&b| b == 0));
        // Truncated download.
        let mut dev = Cursor::new(vec![0x55u8; 4 * MIB as usize]);
        let sha = hex::encode(Sha256::digest(&image));
        let err = write_image(
            &mut dev,
            4 * MIB,
            &gz(&image)[..],
            image.len() as u64 + 4096,
            &sha,
            || {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("early"), "{err}");
        // Too small a card.
        let mut dev = Cursor::new(vec![0u8; MIB as usize]);
        assert!(write_image(
            &mut dev,
            MIB,
            &gz(&image)[..],
            image.len() as u64,
            &sha,
            || {},
            |_| {}
        )
        .unwrap_err()
        .contains("too small"));
    }

    // ---------- slots ----------

    fn slot_card(main: char, a: &str, b: &str) -> CardInfo {
        CardInfo {
            serial: "1234abcd".into(),
            image_version: if main == 'a' { a.into() } else { b.into() },
            revision: 3,
            layout: sdcard::LAYOUT_SLOTS,
            main: main.to_string(),
            slot_a: a.into(),
            slot_b: b.into(),
            ..Default::default()
        }
    }

    fn inputs(
        card: CardInfo,
        booted_sd: bool,
        slot: Option<char>,
        running: &str,
        target: &str,
    ) -> Inputs {
        Inputs {
            probe: Probe {
                state: SdState::Managed,
                size: 8 << 30,
                card: Some(card),
                note: String::new(),
            },
            booted_sd,
            booted_slot: slot,
            running: running.into(),
            serial: "1234abcd".into(),
            revision: 3,
            policy: SdPolicy {
                write_blank: true,
                auto_update: true,
                settle_secs: 600,
                auto_trial: true,
                target_image: target.into(),
                include_password: false,
                mirror_spare: false,
                uboot: false,
                boot_order: String::new(),
            },
            from_server: true,
            forced: None,
            tryboot_ok: true,
            inserted_for: Duration::from_secs(3600),
            healthy_for: Some(Duration::from_secs(3600)),
            uptime: Duration::from_secs(3600),
            retry_in: None,
            quiet: true,
        }
    }

    #[test]
    fn network_boot_puts_running_image_in_spare_slot() {
        let i = inputs(slot_card('a', "v1", ""), false, None, "v2", "v2");
        assert_eq!(
            plan(&i),
            Plan::Slot {
                slot: 'b',
                image: "v2".into(),
                then: Then::Main
            }
        );
        // Already in the spare slot: just switch.
        let i = inputs(slot_card('a', "v1", "v2"), false, None, "v2", "v2");
        assert_eq!(
            plan(&i),
            Plan::Slot {
                slot: 'b',
                image: "v2".into(),
                then: Then::Main
            }
        );
        let i = inputs(slot_card('b', "v1", "v2"), false, None, "v2", "v2");
        assert_eq!(plan(&i), Plan::Idle("Up to date".into()));
    }

    #[test]
    fn spare_slot_gets_a_backup_copy() {
        // Booted from slot A, running v1, spare empty: mirror v1 into B.
        let mut i = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v1");
        i.policy.mirror_spare = true;
        assert_eq!(
            plan(&i),
            Plan::Slot {
                slot: 'b',
                image: "v1".into(),
                then: Then::Mirror
            }
        );
        // Already mirrored, or the option is off: nothing to do.
        let mut j = inputs(slot_card('a', "v1", "v1"), true, Some('a'), "v1", "v1");
        j.policy.mirror_spare = true;
        assert_eq!(plan(&j), Plan::Idle("Up to date".into()));
        assert_eq!(
            plan(&inputs(
                slot_card('a', "v1", ""),
                true,
                Some('a'),
                "v1",
                "v1"
            )),
            Plan::Idle("Up to date".into())
        );
        // Not before the image has proved itself.
        i.healthy_for = Some(Duration::from_secs(30));
        assert!(matches!(plan(&i), Plan::Idle(m) if m.contains("linked")));
        // Network boot, main slot already holds the running image.
        let mut n = inputs(slot_card('b', "", "v2"), false, None, "v2", "v2");
        n.policy.mirror_spare = true;
        assert!(matches!(
            plan(&n),
            Plan::Slot {
                slot: 'a',
                then: Then::Mirror,
                ..
            }
        ));
    }

    #[test]
    fn choosing_a_slot() {
        let i = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v1");
        assert_eq!(
            slot_plan(&i, 'b', false),
            Ok(Plan::Slot {
                slot: 'b',
                image: "v1".into(),
                then: Then::Mirror
            })
        );
        assert!(matches!(
            slot_plan(&i, 'b', true),
            Ok(Plan::Slot {
                then: Then::Main,
                ..
            })
        ));
        // The slot the Pi booted from is never overwritten.
        assert!(slot_plan(&i, 'a', false)
            .unwrap_err()
            .contains("booted from"));
        // A card for another Pi, a trial, a missing card.
        let mut other = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v1");
        other.serial = "other".into();
        assert!(slot_plan(&other, 'b', false).is_err());
        let mut none = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v1");
        none.probe.state = SdState::None;
        assert!(slot_plan(&none, 'b', false)
            .unwrap_err()
            .contains("no SD card"));
        // Network boot may write either slot.
        let n = inputs(slot_card('a', "v0", ""), false, None, "v1", "v1");
        assert!(slot_plan(&n, 'a', true).is_ok());
    }

    #[test]
    fn sd_boot_tries_new_image_in_spare_slot() {
        let i = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v2");
        assert_eq!(
            plan(&i),
            Plan::Slot {
                slot: 'b',
                image: "v2".into(),
                then: Then::Trial { tryboot: true }
            }
        );
        // Not while a call is on the air.
        let mut q = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v2");
        q.quiet = false;
        assert!(matches!(plan(&q), Plan::Idle(m) if m.contains("quiet")));
        // Not until the running image has proved itself.
        let mut h = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v2");
        h.healthy_for = Some(Duration::from_secs(30));
        assert!(matches!(plan(&h), Plan::Idle(m) if m.contains("linked")));
    }

    #[test]
    fn finds_the_card_whatever_its_number() {
        let d = std::env::temp_dir().join(format!("carddev-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(find_card_device(&d), None);
        for f in ["mmcblk2", "mmcblk2p1", "mmcblk2boot0", "null"] {
            std::fs::write(d.join(f), b"").unwrap();
        }
        assert_eq!(find_card_device(&d), Some(d.join("mmcblk2")));
        std::fs::write(d.join("mmcblk0"), b"").unwrap();
        assert_eq!(find_card_device(&d), Some(d.join("mmcblk0")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rescan_unbinds_and_binds_the_controller() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("rescan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dev = root.join("devices/3f300000.mmcnr");
        let drv = root.join("drivers/mmc-bcm2835");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&drv).unwrap();
        std::fs::create_dir_all(root.join("class/mmc_host/mmc0")).unwrap();
        symlink(&dev, root.join("class/mmc_host/mmc0/device")).unwrap();
        symlink(&drv, dev.join("driver")).unwrap();
        assert!(rescan_controller_in(&root));
        assert_eq!(
            std::fs::read_to_string(drv.join("unbind")).unwrap(),
            "3f300000.mmcnr"
        );
        assert_eq!(
            std::fs::read_to_string(drv.join("bind")).unwrap(),
            "3f300000.mmcnr"
        );
        assert!(!rescan_controller_in(&root.join("nothing")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn boot_order_change_rewrites_settings() {
        let mut i = inputs(slot_card('a', "v1", "v1"), true, Some('a'), "v1", "v1");
        i.policy.uboot = true;
        i.policy.boot_order = "main,spare,net".into();
        assert_eq!(plan(&i), Plan::Settings);
        let mut c = slot_card('a', "v1", "v1");
        c.boot_order = "main,spare,net".into();
        let mut i = inputs(c, true, Some('a'), "v1", "v1");
        i.policy.uboot = true;
        i.policy.boot_order = "main,spare,net".into();
        assert_ne!(plan(&i), Plan::Settings);
    }

    #[test]
    fn pi3_tries_only_on_request() {
        let mut i = inputs(slot_card('a', "v1", ""), true, Some('a'), "v1", "v2");
        i.tryboot_ok = false;
        assert!(matches!(plan(&i), Plan::Idle(m) if m.contains("Update SD card now")));
        i.forced = Some(false);
        assert_eq!(
            plan(&i),
            Plan::Slot {
                slot: 'b',
                image: "v2".into(),
                then: Then::Trial { tryboot: false }
            }
        );
    }

    #[test]
    fn failed_image_is_not_retried_on_its_own() {
        let mut c = slot_card('a', "v1", "v2");
        c.failed = vec!["v2".into()];
        let i = inputs(c.clone(), true, Some('a'), "v1", "v2");
        assert!(matches!(plan(&i), Plan::Idle(m) if m.contains("rolled back")));
        let mut f = inputs(c, true, Some('a'), "v1", "v2");
        f.forced = Some(false);
        assert!(matches!(plan(&f), Plan::Slot { slot: 'b', .. }));
    }

    #[test]
    fn trial_is_kept_or_rolled_back() {
        let mut c = slot_card('a', "v1", "v2");
        c.trial = Some(SdTrial {
            slot: "b".into(),
            image: "v2".into(),
            started_at: 0,
        });
        // Running the trial slot, healthy long enough: keep it.
        let i = inputs(c.clone(), true, Some('b'), "v2", "v2");
        assert_eq!(plan(&i), Plan::Commit { slot: 'b' });
        // Not healthy yet: wait.
        let mut w = inputs(c.clone(), true, Some('b'), "v2", "v2");
        w.healthy_for = None;
        w.uptime = Duration::from_secs(60);
        assert!(matches!(plan(&w), Plan::Idle(m) if m.starts_with("Trying image v2")));
        // Never got healthy: roll back with a restart.
        w.uptime = Duration::from_secs(3600);
        assert!(matches!(
            plan(&w),
            Plan::Rollback {
                reboot: true,
                mark_failed: true,
                ..
            }
        ));
        // The firmware already went back to the main slot.
        let b = inputs(c.clone(), true, Some('a'), "v1", "v2");
        assert!(matches!(
            plan(&b),
            Plan::Rollback {
                reboot: false,
                mark_failed: true,
                ..
            }
        ));
        // Network boot: clear the trial, image not blamed.
        let n = inputs(c, false, None, "v2", "v2");
        assert!(matches!(
            plan(&n),
            Plan::Rollback {
                mark_failed: false,
                ..
            }
        ));
    }

    #[test]
    fn settings_update_does_not_require_radio_link() {
        let mut c = slot_card('a', "v1", "");
        c.revision = 2;
        let mut i = inputs(c, true, Some('a'), "v1", "v2");
        i.healthy_for = None;
        assert_eq!(plan(&i), Plan::Settings);
    }

    #[test]
    fn old_layout_and_settings() {
        let mut old = slot_card('a', "v1", "");
        old.layout = 0;
        assert_eq!(plan(&inputs(old, false, None, "v1", "v1")), Plan::Full);
        let mut c = slot_card('a', "v1", "");
        c.revision = 2;
        assert_eq!(
            plan(&inputs(c, true, Some('a'), "v1", "v1")),
            Plan::Settings
        );
    }

    fn slot_tar(files: &[(&str, &[u8])], bad: bool) -> Vec<u8> {
        let mut sums = String::new();
        for (n, d) in files {
            let h = if bad {
                "0".repeat(64)
            } else {
                hex::encode(Sha256::digest(d))
            };
            sums.push_str(&format!("{h}  {n}\n"));
        }
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut add = |n: &str, d: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_size(d.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, n, d).unwrap();
        };
        add("SHA256SUMS", sums.as_bytes());
        for (n, d) in files {
            add(n, d);
        }
        t.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn fill_slot_on_a_card() {
        let info = slot_card('a', "v1", "");
        let json = serde_json::to_vec(&info).unwrap();
        let img = fat_card(b"DMRBOOT    ", &[("card.json", &json)]);
        let path = std::env::temp_dir().join(format!("dmrboot-slot-{}.img", std::process::id()));
        std::fs::write(&path, img).unwrap();
        with_fs(&path, |fs| set_main(fs, 'a')).unwrap();
        let kernel: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        let initramfs: &[u8] = b"initramfs bytes";
        let files: Vec<(&str, &[u8])> = vec![
            ("kernel8.img", &kernel),
            ("initramfs.cpio.gz", initramfs),
            ("overlays/disable-bt.dtbo", b"dtbo"),
        ];
        let total = kernel.len() as u64 + initramfs.len() as u64 + 4;
        fill_slot(
            &path,
            'b',
            &slot_tar(&files, false)[..],
            total,
            false,
            |_| {},
        )
        .unwrap();
        let back = with_fs(&path, |fs| Ok(read_file(fs, "slot-b/kernel8.img"))).unwrap();
        assert_eq!(back.as_deref(), Some(&kernel[..]));
        // The card's U-Boot checks the slot against these sums before it boots.
        let sums = with_fs(&path, |fs| Ok(read_file(fs, "slot-b/dmrsums.env"))).unwrap();
        assert_eq!(
            String::from_utf8(sums.unwrap()).unwrap(),
            sdcard::slot_sums(
                &hex::encode(Sha256::digest(&kernel)),
                &hex::encode(Sha256::digest(initramfs))
            )
        );
        // Refilling replaces the slot; a bad checksum fails.
        let err = fill_slot(
            &path,
            'b',
            &slot_tar(&files, true)[..],
            total,
            false,
            |_| {},
        )
        .unwrap_err();
        assert!(err.contains("checksum"), "{err}");
        // slot.txt decides the main slot.
        with_fs(&path, |fs| set_main(fs, 'b')).unwrap();
        let p = probe(&path);
        assert_eq!(p.state, SdState::Managed);
        assert_eq!(p.card.unwrap().main, "b");
        std::fs::remove_file(path).unwrap();
    }
}
