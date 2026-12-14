//! Boot log: every file a Pi asks for over TFTP or HTTP while it boots, and
//! how each request ended. This is the only place to see a Pi that fails
//! during network boot, because it has not started the agent yet. It also
//! works out how far a Pi's current boot has got.

use anyhow::Result;
use rusqlite::params;

use crate::db::{now, Db};
use crate::AppState;

/// How long entries are kept.
const KEEP_DAYS: i64 = 30;

/// Files the Pi firmware looks for but does not need. "Not found" for these
/// is normal and only informational.
const OPTIONAL: &[&str] = &[
    "autoboot.txt",
    "bootcfg.txt",
    "bootsig.bin",
    "recovery.elf",
    "recovery.bin",
    "recovery7.img",
    "armstub8.bin",
    "armstub8-2712.bin",
    "armstub8-gic.bin",
    "dt-blob.bin",
    "tryboot.txt",
    "pieeprom.sig",
    "pieeprom.upd",
    "vl805.sig",
];

/// True for a file the firmware may ask for without needing it.
pub fn optional(file: &str) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    OPTIONAL.contains(&name) || name.starts_with("step-")
}

#[derive(Debug, Clone)]
pub struct BootRow {
    pub id: i64,
    pub at: i64,
    pub ip: String,
    /// Serial from the request path; empty for the first requests of a Pi 3B+
    /// and anything else that comes without a serial folder.
    pub serial: String,
    /// `tftp` or `http`.
    pub via: String,
    pub file: String,
    pub bytes: i64,
    /// File size, when known (0 for not found).
    pub total: i64,
    /// `sending`, `sent`, `size check`, `optional`, `not found`, `timeout` or `aborted`.
    pub result: String,
    pub note: String,
    /// Last progress update.
    pub updated: i64,
}

impl BootRow {
    pub fn is_problem(&self) -> bool {
        !matches!(
            self.result.as_str(),
            "sent" | "sending" | "size check" | "optional"
        )
    }
    /// Who asked: the serial when the path has one, else the address.
    pub fn client(&self) -> String {
        if self.serial.is_empty() {
            self.ip.clone()
        } else {
            self.serial.clone()
        }
    }
    /// When the row last changed.
    pub fn last(&self) -> i64 {
        self.at.max(self.updated)
    }
    pub fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }
}

const COLS: &str = "id,at,ip,serial,via,file,bytes,total,result,note,updated";

fn row(r: &rusqlite::Row) -> rusqlite::Result<BootRow> {
    Ok(BootRow {
        id: r.get(0)?,
        at: r.get(1)?,
        ip: r.get(2)?,
        serial: r.get(3)?,
        via: r.get(4)?,
        file: r.get(5)?,
        bytes: r.get(6)?,
        total: r.get(7)?,
        result: r.get(8)?,
        note: r.get(9)?,
        updated: r.get(10)?,
    })
}

impl Db {
    /// Adds a row and returns its id. A "not found" for an optional file is
    /// stored as `optional`.
    #[allow(clippy::too_many_arguments)]
    pub fn log_boot(
        &self,
        ip: &str,
        serial: &str,
        via: &str,
        file: &str,
        bytes: usize,
        total: usize,
        result: &str,
        note: &str,
    ) -> i64 {
        let result = if result == "not found" && optional(file) {
            "optional"
        } else {
            result
        };
        let note = if result == "optional" && note.starts_with("step-") {
            note
        } else if result == "optional"
            && file
                .rsplit('/')
                .next()
                .is_some_and(|n| n.starts_with("step-"))
            && note.is_empty()
        {
            "progress marker from U-Boot: network is up"
        } else if result == "optional" && note.is_empty() {
            "optional file the firmware checks for; not needed"
        } else {
            note
        };
        let t = now();
        self.with_conn(|c| {
            c.execute(
                "INSERT INTO boot_log(at,ip,serial,via,file,bytes,total,result,note,updated) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?1)",
                params![t, ip, serial, via, file, bytes as i64, total as i64, result, note],
            )?;
            let id = c.last_insert_rowid();
            c.execute(
                "DELETE FROM boot_log WHERE at<?1",
                [t - KEEP_DAYS * 86_400],
            )?;
            Ok(id)
        })
        .unwrap_or(0)
    }

    /// Finishes a row written as `sending` when the transfer started.
    pub fn update_boot(&self, id: i64, bytes: usize, result: &str, note: &str) {
        let _ = self.with_conn(|c| {
            c.execute(
                "UPDATE boot_log SET bytes=?2, result=?3, note=?4, updated=?5 WHERE id=?1",
                params![id, bytes as i64, result, note, now()],
            )
        });
    }

    /// Progress of a transfer that is still running.
    pub fn boot_progress_bytes(&self, id: i64, bytes: usize) {
        let _ = self.with_conn(|c| {
            c.execute(
                "UPDATE boot_log SET bytes=?2, updated=?3 WHERE id=?1",
                params![id, bytes as i64, now()],
            )
        });
    }

    /// Newest first. `problems_only` hides the requests that were served.
    pub fn boot_log(&self, limit: i64, problems_only: bool, client: &str) -> Result<Vec<BootRow>> {
        self.with_conn(|c| {
            let mut sql = format!("SELECT {COLS} FROM boot_log WHERE 1=1");
            if problems_only {
                sql.push_str(" AND result NOT IN ('sent','sending','size check','optional')");
            }
            if !client.is_empty() {
                sql.push_str(" AND (ip=?2 OR serial=?2)");
            }
            sql.push_str(" ORDER BY id DESC LIMIT ?1");
            let mut st = c.prepare(&sql)?;
            let rows = if client.is_empty() {
                st.query_map([limit], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                st.query_map(params![limit, client], row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            Ok(rows)
        })
    }

    /// The rows of a Pi's latest boot attempt (by serial or the address it
    /// booted from), newest first: requests that follow each other with less
    /// than three minutes between one ending and the next starting.
    pub fn boot_attempt(&self, serial: &str, ip: &str) -> Result<Vec<BootRow>> {
        let rows = self.with_conn(|c| {
            let mut st = c.prepare(&format!(
                "SELECT {COLS} FROM boot_log WHERE serial=?1 OR (serial='' AND ip=?2) ORDER BY id DESC LIMIT 400"
            ))?;
            let r = st
                .query_map(params![serial, ip], row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(r)
        })?;
        let mut out: Vec<BootRow> = Vec::new();
        for r in rows {
            if let Some(prev) = out.last() {
                if prev.at - r.last() > 180 {
                    break;
                }
            }
            out.push(r);
        }
        Ok(out)
    }

    /// Deletes entries older than `days` (0 = all). Returns how many.
    pub fn clear_boot_log(&self, days: i64) -> Result<usize> {
        let cutoff = if days <= 0 {
            i64::MAX
        } else {
            now() - days * 86_400
        };
        self.with_conn(|c| c.execute("DELETE FROM boot_log WHERE at<?1", [cutoff]))
    }
}

/// How far a Pi's current network boot has got.
#[derive(Debug, Clone, PartialEq)]
pub enum BootStage {
    /// Downloading: overall percentage and the file in progress.
    Loading { pct: u8, file: String },
    /// Nothing has moved for a while.
    Stalled { pct: u8, file: String },
    /// A transfer failed and nothing followed.
    Failed { pct: u8, file: String },
    /// All files sent; waiting for Linux and the agent to come up.
    Starting,
    /// Everything was sent long ago but the Pi never checked in.
    NoCheckIn,
}

impl BootStage {
    pub fn label(&self) -> String {
        match self {
            BootStage::Loading { pct, file } => format!("Booting {pct}% · {file}"),
            BootStage::Stalled { pct, file } => format!("Stalled at {pct}% · {file}"),
            BootStage::Failed { pct, file } => format!("Boot failed at {pct}% · {file}"),
            BootStage::Starting => "Starting Linux (100%)".into(),
            BootStage::NoCheckIn => "Files sent, never checked in".into(),
        }
    }
    pub fn class(&self) -> &'static str {
        match self {
            BootStage::Loading { .. } | BootStage::Starting => "info plain",
            BootStage::Stalled { .. } | BootStage::NoCheckIn => "warn plain",
            BootStage::Failed { .. } => "err plain",
        }
    }
}

/// Size of a file as the server would serve it to this Pi.
fn size_of(state: &AppState, serial: &str, name: &str) -> u64 {
    match crate::vfs::resolve(state, &format!("{serial}/{name}")) {
        Some(crate::vfs::Resolved::File(p)) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
        Some(crate::vfs::Resolved::Generated(b)) => b.len() as u64,
        None => 0,
    }
}

/// The big files this Pi needs from the server.
fn needed(d: &crate::db::Device, attempt: &[BootRow]) -> Vec<&'static str> {
    use dmrboot_core::PiModel;
    let mut files = Vec::new();
    match PiModel::parse(&d.model) {
        PiModel::Pi3BPlus | PiModel::Zero2W => files.push("start.elf"),
        PiModel::Pi4 => files.push("start4.elf"),
        // The Pi 5 has its firmware in the EEPROM.
        PiModel::Pi5 => {}
        PiModel::Unknown => {
            if attempt.iter().any(|r| r.name() == "start4.elf") {
                files.push("start4.elf");
            } else if attempt.iter().any(|r| r.name() == "start.elf") {
                files.push("start.elf");
            }
        }
    }
    if attempt
        .iter()
        .any(|r| r.name() == dmrboot_core::boot::UBOOT)
    {
        files.push(dmrboot_core::boot::UBOOT);
    }
    files.push("kernel8.img");
    if attempt
        .iter()
        .any(|r| r.name() == dmrboot_core::boot::STAGE1)
    {
        files.push(dmrboot_core::boot::STAGE1);
    }
    files.push("initramfs.cpio.gz");
    files
}

/// Where this Pi's current network boot stands, or None when it is not
/// booting (checked in since, or no recent attempt).
pub fn stage(state: &AppState, d: &crate::db::Device) -> Option<BootStage> {
    let attempt = state.db.boot_attempt(&d.serial, &d.last_ip).ok()?;
    let newest = attempt.first()?;
    let start = attempt.last()?.at;
    let t = now();
    if t - newest.last() > 2 * 3600 || d.last_seen >= start {
        return None;
    }
    let files = needed(d, &attempt);
    let mut total = 0u64;
    let mut done = 0u64;
    for name in &files {
        let size = size_of(state, &d.serial, name);
        total += size;
        let rows: Vec<&BootRow> = attempt.iter().filter(|r| r.name() == *name).collect();
        let got = if rows.iter().any(|r| r.result == "sent") {
            size
        } else {
            rows.iter()
                .filter(|r| r.result != "size check")
                .map(|r| r.bytes.max(0) as u64)
                .max()
                .unwrap_or(0)
                .min(size)
        };
        done += got;
    }
    let pct = (done * 100).checked_div(total).unwrap_or(0).min(100) as u8;
    if let Some(r) = attempt.iter().find(|r| r.result == "sending") {
        let file = r.name().to_string();
        if t - r.last() > 60 {
            return Some(BootStage::Stalled { pct, file });
        }
        return Some(BootStage::Loading { pct, file });
    }
    if matches!(newest.result.as_str(), "timeout" | "aborted" | "not found") {
        return Some(BootStage::Failed {
            pct,
            file: newest.name().to_string(),
        });
    }
    if total > 0 && done >= total {
        if t - newest.last() > 600 {
            return Some(BootStage::NoCheckIn);
        }
        return Some(BootStage::Starting);
    }
    let file = newest.name().to_string();
    if t - newest.last() > 120 {
        return Some(BootStage::Stalled { pct, file });
    }
    Some(BootStage::Loading { pct, file })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_filters_and_clears() {
        let db = Db::memory();
        db.log_boot(
            "203.0.113.5",
            "9f3a21c7",
            "tftp",
            "start4.elf",
            2_000_000,
            2_000_000,
            "sent",
            "",
        );
        db.log_boot(
            "203.0.113.5",
            "9f3a21c7",
            "tftp",
            "kernel8.img",
            800,
            9000,
            "timeout",
            "no reply",
        );
        db.log_boot("203.0.113.6", "", "http", "x", 0, 0, "not found", "");
        db.log_boot(
            "203.0.113.6",
            "",
            "tftp",
            "recovery.elf",
            0,
            0,
            "not found",
            "",
        );
        assert_eq!(db.boot_log(10, false, "").unwrap().len(), 4);
        assert_eq!(db.boot_log(10, true, "").unwrap().len(), 2);
        assert_eq!(db.boot_log(10, false, "9f3a21c7").unwrap().len(), 2);
        let rows = db.boot_log(10, false, "203.0.113.6").unwrap();
        assert_eq!(rows[0].result, "optional");
        assert_eq!(db.clear_boot_log(0).unwrap(), 4);
        assert!(db.boot_log(10, false, "").unwrap().is_empty());
    }

    #[test]
    fn optional_files() {
        assert!(optional("9f3a21c7/recovery.elf"));
        assert!(optional("bootsig.bin"));
        assert!(!optional("9f3a21c7/start.elf"));
        assert!(optional("9f3a21c7/step-dhcp-ok"));
    }

    #[test]
    fn attempt_groups_close_requests() {
        let db = Db::memory();
        db.log_boot("203.0.113.5", "9f3a21c7", "tftp", "a", 1, 1, "sent", "");
        let id = db.log_boot("203.0.113.5", "9f3a21c7", "tftp", "b", 0, 10, "sending", "");
        db.boot_progress_bytes(id, 5);
        let a = db.boot_attempt("9f3a21c7", "203.0.113.5").unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].bytes, 5);
    }
}
