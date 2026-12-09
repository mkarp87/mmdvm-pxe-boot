//! Callsign lookup: the RadioID user list (CSV) imported into SQLite.
//! Downloaded on demand and then daily; a CSV can also be uploaded by hand.

use std::io::Read;

use anyhow::{bail, Context, Result};
use rusqlite::params;

use crate::db::{now, Db};

pub const DEFAULT_URL: &str = "https://radioid.net/static/user.csv";
const MAX_BYTES: u64 = 200 * 1024 * 1024;

pub struct Status {
    pub count: i64,
    pub updated_at: Option<i64>,
    pub last_error: String,
    pub url: String,
    pub auto: bool,
}

pub fn status(db: &Db) -> Status {
    let count = db
        .with_conn(|c| c.query_row("SELECT COUNT(*) FROM radioid", [], |r| r.get(0)))
        .unwrap_or(0);
    Status {
        count,
        updated_at: db
            .setting("radioid_updated_at")
            .and_then(|v| v.parse().ok()),
        last_error: db.setting_or("radioid_error", ""),
        url: db.setting_or("radioid_url", DEFAULT_URL),
        auto: db.setting_bool("radioid_auto", true),
    }
}

/// Finds a column by any of its known header names.
fn col(headers: &csv::StringRecord, names: &[&str]) -> Option<usize> {
    headers.iter().position(|h| {
        let h = h.trim().trim_start_matches('\u{feff}').to_ascii_lowercase();
        names.contains(&h.as_str())
    })
}

/// Replaces the table with the contents of a RadioID-style CSV. Returns rows imported.
pub fn import_csv(db: &Db, data: impl Read) -> Result<usize> {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).from_reader(data);
    let headers = rdr.headers().context("reading the CSV header")?.clone();
    let id = col(&headers, &["radio_id", "id", "dmr_id", "dmrid"]).context("no RADIO_ID column")?;
    let call = col(&headers, &["callsign", "call"]).context("no CALLSIGN column")?;
    let first = col(&headers, &["first_name", "fname", "firstname", "name"]);
    let last = col(&headers, &["last_name", "surname", "lastname"]);
    let city = col(&headers, &["city"]);
    let state = col(&headers, &["state"]);
    let country = col(&headers, &["country"]);

    let get = |r: &csv::StringRecord, i: Option<usize>| -> String {
        i.and_then(|i| r.get(i)).unwrap_or("").trim().to_string()
    };
    let n = db.with_conn(|c| {
        let tx = c.transaction()?;
        tx.execute("DELETE FROM radioid", [])?;
        let mut n = 0usize;
        {
            let mut st = tx.prepare(
                "INSERT OR REPLACE INTO radioid(id, callsign, name, location) VALUES(?1,?2,?3,?4)",
            )?;
            for rec in rdr.records().flatten() {
                let Some(rid) = rec.get(id).and_then(|v| v.trim().parse::<i64>().ok()) else {
                    continue;
                };
                let cs = rec.get(call).unwrap_or("").trim().to_ascii_uppercase();
                if cs.is_empty() {
                    continue;
                }
                let name = [get(&rec, first), get(&rec, last)]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                let loc = [get(&rec, city), get(&rec, state), get(&rec, country)]
                    .iter()
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                st.execute(params![rid, cs, name, loc])?;
                n += 1;
            }
        }
        tx.commit()?;
        Ok(n)
    })?;
    if n == 0 {
        bail!("the file had no usable rows");
    }
    db.set_setting("radioid_updated_at", &now().to_string())?;
    db.set_setting("radioid_error", "")?;
    Ok(n)
}

/// Every ID as `id callsign name`, one per line: the DMRIds.dat form. Names
/// have their spaces folded so a line always has three fields.
pub fn dmr_ids_text(db: &Db) -> Result<String> {
    db.with_conn(|c| {
        let mut st = c.prepare("SELECT id, callsign, name FROM radioid ORDER BY id")?;
        let mut rows = st.query([])?;
        let mut out = String::new();
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let call: String = r.get(1)?;
            let name: String = r.get(2)?;
            let call: String = call.split_whitespace().collect();
            let name = name.split_whitespace().collect::<Vec<_>>().join("_");
            if call.is_empty() {
                continue;
            }
            out.push_str(&format!("{id} {call} {name}\n"));
        }
        Ok(out)
    })
}

/// Downloads the list from the configured URL and imports it. Blocking.
pub fn update(db: &Db) -> Result<usize> {
    let url = db.setting_or("radioid_url", DEFAULT_URL);
    let res = (|| -> Result<usize> {
        let mut resp = ureq::get(&url)
            .header("User-Agent", "mmdvm-pxe-boot")
            .call()
            .with_context(|| format!("downloading {url}"))?;
        let reader = resp.body_mut().as_reader().take(MAX_BYTES);
        import_csv(db, reader)
    })();
    if let Err(e) = &res {
        let _ = db.set_setting("radioid_error", &format!("{e:#}"));
    }
    res
}

/// Daily refresh while automatic updates are on (first run shortly after start).
pub fn spawn_updater(db: Db) {
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        loop {
            let s = status(&db);
            let due = s.updated_at.map(|t| now() - t > 86_400).unwrap_or(true);
            if s.auto && due {
                let d = db.clone();
                match tokio::task::spawn_blocking(move || update(&d)).await {
                    Ok(Ok(n)) => tracing::info!(rows = n, "RadioID list updated"),
                    Ok(Err(e)) => tracing::warn!("RadioID update failed: {e:#}"),
                    Err(_) => {}
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_radioid_csv() {
        let db = Db::memory();
        let csv = "RADIO_ID,CALLSIGN,FIRST_NAME,LAST_NAME,CITY,STATE,COUNTRY\n\
                   3100001,n0call,Pat,Example,Springfield,Illinois,United States\n\
                   bad,X,,,,,\n\
                   3100002,N0CALL,\"Lee, Jr\",,,,\n";
        assert_eq!(import_csv(&db, csv.as_bytes()).unwrap(), 2);
        let got = db.lookup_ids(&[3100001, 3100002, 9]).unwrap();
        assert!(got.contains(&(3100001, "N0CALL".into(), "Pat Example".into())));
        assert!(got.contains(&(3100002, "N0CALL".into(), "Lee, Jr".into())));
        assert_eq!(status(&db).count, 2);
        // The form the Pis read: three fields per line, spaces in names folded.
        assert_eq!(
            dmr_ids_text(&db).unwrap(),
            "3100001 N0CALL Pat_Example\n3100002 N0CALL Lee,_Jr\n"
        );
    }
}
