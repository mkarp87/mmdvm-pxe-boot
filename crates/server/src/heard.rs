//! Last heard (RF calls) and streamed log lines from the Pis, with retention.

use anyhow::Result;
use dmrboot_core::wire::{Call, HeardRow, LogLine};
use rusqlite::{params, params_from_iter, Row};

use crate::db::{now, Db};

/// Calls and log lines older than this are deleted (days).
pub fn retention_days(db: &Db) -> i64 {
    db.setting_i64("history_days", 30).clamp(1, 3650)
}

#[derive(Debug, Clone)]
pub struct HeardEntry {
    pub device_id: i64,
    pub hostname: String,
    pub row: HeardRow,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub id: i64,
    pub at: i64,
    pub program: String,
    pub line: String,
}

const HEARD_COLS: &str =
    "h.device_id, d.config, h.started_at, h.mode, h.slot, h.src_id, h.src_info, \
    COALESCE(r.callsign,''), COALESCE(r.name,''), h.dst_id, h.grp, h.outcome, h.duration, h.ber, \
    h.loss, h.rssi_ave";

fn heard_from_row(r: &Row) -> rusqlite::Result<HeardEntry> {
    let config: String = r.get(1)?;
    let hostname = serde_json::from_str::<dmrboot_core::DeviceConfig>(&config)
        .map(|c| c.hostname)
        .unwrap_or_default();
    let src_info: String = r.get(6)?;
    let mut callsign: String = r.get(7)?;
    // MMDVM-Host's own lookup is empty here (no DMRIds.dat), so it is usually
    // the ID again; use it only when it looks like a callsign.
    if callsign.is_empty() && src_info.chars().any(|c| c.is_ascii_alphabetic()) {
        callsign = src_info;
    }
    // A call still "active" after 5 minutes never got its end (Pi rebooted,
    // or the upload was lost): show it as lost instead of on air forever.
    let mut outcome: String = r.get(11)?;
    let started: i64 = r.get(2)?;
    if outcome == "active" && now() - started > 300 {
        outcome = "lost".into();
    }
    Ok(HeardEntry {
        device_id: r.get(0)?,
        hostname,
        row: HeardRow {
            started_at: r.get::<_, i64>(2)? as u64,
            mode: r.get(3)?,
            slot: r.get::<_, Option<i64>>(4)?.map(|s| s as u8),
            src_id: r.get::<_, i64>(5)? as u32,
            callsign,
            name: r.get(8)?,
            dst_id: r.get::<_, i64>(9)? as u32,
            group: r.get::<_, i64>(10)? != 0,
            outcome,
            duration: r.get::<_, Option<f64>>(12)?.map(|v| v as f32),
            ber: r.get::<_, Option<f64>>(13)?.map(|v| v as f32),
            loss: r.get::<_, Option<f64>>(14)?.map(|v| v as f32),
            rssi_ave: r.get::<_, Option<i64>>(15)?.map(|v| v as i32),
        },
    })
}

impl Db {
    /// Inserts or updates calls (one row per device and call key).
    pub fn record_calls(&self, device_id: i64, calls: &[Call]) -> Result<()> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare_cached(
                    "INSERT INTO last_heard(device_id, call_key, started_at, mode, slot, src_id, src_info,
                        dst_id, grp, duration, ber, loss, rssi_min, rssi_max, rssi_ave, outcome)
                     VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
                     ON CONFLICT(device_id, call_key) DO UPDATE SET
                        duration=COALESCE(excluded.duration, duration), ber=COALESCE(excluded.ber, ber),
                        loss=COALESCE(excluded.loss, loss), rssi_min=COALESCE(excluded.rssi_min, rssi_min),
                        rssi_max=COALESCE(excluded.rssi_max, rssi_max), rssi_ave=COALESCE(excluded.rssi_ave, rssi_ave),
                        outcome=excluded.outcome",
                )?;
                for k in calls {
                    st.execute(params![
                        device_id,
                        k.key.chars().take(64).collect::<String>(),
                        k.started_at as i64,
                        k.mode.chars().take(8).collect::<String>(),
                        k.slot.map(i64::from),
                        k.src_id as i64,
                        k.src_info.chars().take(32).collect::<String>(),
                        k.dst_id as i64,
                        k.group as i64,
                        k.duration.map(f64::from),
                        k.ber.map(f64::from),
                        k.loss.map(f64::from),
                        k.rssi.map(|r| r.min as i64),
                        k.rssi.map(|r| r.max as i64),
                        k.rssi.map(|r| r.ave as i64),
                        k.outcome.chars().take(12).collect::<String>(),
                    ])?;
                }
            }
            tx.commit()
        })
    }

    pub fn record_logs(&self, device_id: i64, lines: &[LogLine]) -> Result<()> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare_cached(
                    "INSERT INTO device_log(device_id, at, program, line) VALUES(?1,?2,?3,?4)",
                )?;
                for l in lines {
                    st.execute(params![
                        device_id,
                        l.at as i64,
                        l.program.chars().take(24).collect::<String>(),
                        l.line.chars().take(1000).collect::<String>(),
                    ])?;
                }
            }
            tx.commit()
        })
    }

    /// Newest first. `device` limits to one Pi; `before` pages back by time.
    pub fn last_heard(&self, device: Option<i64>, limit: i64) -> Result<Vec<HeardEntry>> {
        self.with_conn(|c| {
            let sql = format!(
                "SELECT {HEARD_COLS} FROM last_heard h JOIN devices d ON d.id=h.device_id
                 LEFT JOIN radioid r ON r.id=h.src_id
                 WHERE (?1 IS NULL OR h.device_id=?1)
                 ORDER BY h.started_at DESC, h.id DESC LIMIT ?2"
            );
            let mut st = c.prepare(&sql)?;
            let rows = st.query_map(params![device, limit], heard_from_row)?;
            rows.collect()
        })
    }

    /// Calls and distinct sources heard since `since`, per device.
    pub fn heard_counts(&self, since: i64) -> Result<(i64, i64)> {
        self.with_conn(|c| {
            c.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT src_id) FROM last_heard WHERE started_at>=?1",
                [since],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
    }

    /// Log lines after `after_id` (oldest first), or the newest `limit` lines.
    pub fn device_logs(
        &self,
        device_id: i64,
        after_id: Option<i64>,
        program: Option<&str>,
        limit: i64,
    ) -> Result<Vec<LogEntry>> {
        self.with_conn(|c| {
            let map = |r: &Row| {
                Ok(LogEntry {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    program: r.get(2)?,
                    line: r.get(3)?,
                })
            };
            let mut out: Vec<LogEntry> = match after_id {
                Some(a) => {
                    let mut st = c.prepare(
                        "SELECT id, at, program, line FROM device_log
                         WHERE device_id=?1 AND id>?2 AND (?3 IS NULL OR program=?3)
                         ORDER BY id ASC LIMIT ?4",
                    )?;
                    let rows = st.query_map(params![device_id, a, program, limit], map)?;
                    rows.collect::<rusqlite::Result<_>>()?
                }
                None => {
                    let mut st = c.prepare(
                        "SELECT id, at, program, line FROM device_log
                         WHERE device_id=?1 AND (?2 IS NULL OR program=?2)
                         ORDER BY id DESC LIMIT ?3",
                    )?;
                    let rows = st.query_map(params![device_id, program, limit], map)?;
                    let mut v = rows.collect::<rusqlite::Result<Vec<_>>>()?;
                    v.reverse();
                    v
                }
            };
            out.truncate(limit as usize);
            Ok(out)
        })
    }

    pub fn log_programs(&self, device_id: i64) -> Result<Vec<String>> {
        self.with_conn(|c| {
            let mut st = c.prepare(
                "SELECT DISTINCT program FROM device_log WHERE device_id=?1 ORDER BY program",
            )?;
            let rows = st.query_map([device_id], |r| r.get(0))?;
            rows.collect()
        })
    }

    /// Deletes history older than the retention period. Returns rows removed.
    pub fn prune_history(&self, days: i64) -> Result<usize> {
        let cutoff = now() - days * 86_400;
        self.with_conn(|c| {
            let a = c.execute("DELETE FROM last_heard WHERE started_at<?1", [cutoff])?;
            let b = c.execute("DELETE FROM device_log WHERE at<?1", [cutoff])?;
            Ok(a + b)
        })
    }

    /// Clears logs on request (Site settings). `days` 0 clears everything,
    /// otherwise only entries older than that. Returns rows removed for
    /// (Pi program logs, last heard, audit log).
    pub fn clear_logs(
        &self,
        device_log: bool,
        heard: bool,
        audit: bool,
        days: i64,
    ) -> Result<(usize, usize, usize)> {
        let cutoff = if days <= 0 {
            i64::MAX
        } else {
            now() - days * 86_400
        };
        let r = self.with_conn(|c| {
            let a = if device_log {
                c.execute("DELETE FROM device_log WHERE at<?1", [cutoff])?
            } else {
                0
            };
            let b = if heard {
                c.execute("DELETE FROM last_heard WHERE started_at<?1", [cutoff])?
            } else {
                0
            };
            let d = if audit {
                c.execute("DELETE FROM audit WHERE at<?1", [cutoff])?
            } else {
                0
            };
            Ok((a, b, d))
        })?;
        if r.0 + r.1 + r.2 > 0 {
            // Give the space back to the disk.
            let _ = self.with_conn(|c| c.execute_batch("VACUUM"));
        }
        Ok(r)
    }

    /// Callsign and name for a set of IDs.
    pub fn lookup_ids(&self, ids: &[u32]) -> Result<Vec<(u32, String, String)>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|c| {
            let marks = vec!["?"; ids.len()].join(",");
            let mut st = c.prepare(&format!(
                "SELECT id, callsign, name FROM radioid WHERE id IN ({marks})"
            ))?;
            let rows = st.query_map(params_from_iter(ids.iter()), |r| {
                Ok((r.get::<_, i64>(0)? as u32, r.get(1)?, r.get(2)?))
            })?;
            rows.collect()
        })
    }
}

/// Hourly: drop history past the retention period.
pub fn spawn_pruner(db: Db) {
    tokio::spawn(async move {
        loop {
            let d = db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let days = retention_days(&d);
                match d.prune_history(days) {
                    Ok(n) if n > 0 => {
                        tracing::info!(removed = n, days, "pruned old last heard and logs")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::warn!("pruning history: {e:#}"),
                }
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use dmrboot_core::wire::Rssi;

    fn call(key: &str, outcome: &str) -> Call {
        Call {
            key: key.into(),
            mode: "DMR".into(),
            started_at: now() as u64,
            slot: Some(2),
            src_id: 3100001,
            src_info: "3100001".into(),
            dst_id: 91,
            group: true,
            outcome: outcome.into(),
            duration: None,
            ber: None,
            loss: None,
            rssi: None,
        }
    }

    #[test]
    fn calls_update_in_place_and_join_callsigns() {
        let db = Db::memory();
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
        db.with_conn(|c| {
            c.execute(
                "INSERT INTO radioid(id, callsign, name, location) VALUES(3100001,'N0CALL','Pat','Somewhere')",
                [],
            )
        })
        .unwrap();
        db.record_calls(id, &[call("b1-1", "active")]).unwrap();
        let mut end = call("b1-1", "end");
        end.duration = Some(4.2);
        end.ber = Some(0.3);
        end.rssi = Some(Rssi {
            min: -90,
            max: -80,
            ave: -85,
        });
        db.record_calls(id, &[end]).unwrap();
        let rows = db.last_heard(Some(id), 10).unwrap();
        assert_eq!(rows.len(), 1);
        let r = &rows[0].row;
        assert_eq!(r.outcome, "end");
        assert_eq!(r.callsign, "N0CALL");
        assert_eq!(r.rssi_ave, Some(-85));
        assert_eq!(r.duration, Some(4.2));
    }

    #[test]
    fn clearing_logs() {
        let db = Db::memory();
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
        let line = |at: u64| LogLine {
            at,
            program: "agent".into(),
            line: "x".into(),
        };
        db.record_logs(id, &[line(1000), line(now() as u64)])
            .unwrap();
        db.audit("admin", "test", "x");
        // Older than a day: only the old line goes; audit untouched.
        assert_eq!(db.clear_logs(true, true, false, 1).unwrap(), (1, 0, 0));
        assert_eq!(db.device_logs(id, None, None, 10).unwrap().len(), 1);
        // Everything.
        let (a, _, c) = db.clear_logs(true, false, true, 0).unwrap();
        assert_eq!((a, c), (1, 1));
        assert!(db.audit_list(10).unwrap().is_empty());
    }

    #[test]
    fn logs_page_and_prune() {
        let db = Db::memory();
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
        let lines: Vec<LogLine> = (0..5)
            .map(|i| LogLine {
                at: now() as u64,
                program: "MMDVM-Host".into(),
                line: format!("line {i}"),
            })
            .collect();
        db.record_logs(id, &lines).unwrap();
        let last = db.device_logs(id, None, None, 3).unwrap();
        assert_eq!(
            last.iter().map(|l| l.line.as_str()).collect::<Vec<_>>(),
            ["line 2", "line 3", "line 4"]
        );
        let after = db.device_logs(id, Some(last[0].id), None, 100).unwrap();
        assert_eq!(after.len(), 2);
        db.record_logs(
            id,
            &[LogLine {
                at: 1000,
                program: "agent".into(),
                line: "old".into(),
            }],
        )
        .unwrap();
        assert_eq!(db.prune_history(30).unwrap(), 1);
    }
}
