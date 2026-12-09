//! SQLite storage. About ten devices, so one connection behind a mutex is plenty.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use dmrboot_core::profiles::BoardProfile;
use dmrboot_core::wire::{Command, CommandKind, Heartbeat};
use dmrboot_core::DeviceConfig;
use rusqlite::{params, Connection, OptionalExtension, Row};

/// A device counts as online when heard within this many seconds: four
/// heartbeats, at least 90.
static ONLINE_SECS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(90);

pub fn set_heartbeat_secs(secs: u64) {
    ONLINE_SECS.store(
        (secs as i64 * 4).max(90),
        std::sync::atomic::Ordering::Relaxed,
    );
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS devices (
    id INTEGER PRIMARY KEY,
    serial TEXT NOT NULL UNIQUE,
    mac TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'pending',
    fingerprint TEXT NOT NULL,
    first_seen INTEGER NOT NULL,
    last_seen INTEGER NOT NULL,
    last_ip TEXT NOT NULL DEFAULT '',
    last_boot INTEGER,
    config TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    image_pin TEXT,
    sd_include_password INTEGER NOT NULL DEFAULT 0,
    sd_built_revision INTEGER,
    sd_built_image TEXT,
    sd_built_at INTEGER,
    status TEXT,
    approved_at INTEGER,
    maint_otp TEXT,
    maint_until INTEGER
);
CREATE TABLE IF NOT EXISTS commands (
    id INTEGER PRIMARY KEY,
    device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    created_by TEXT NOT NULL,
    delivered_at INTEGER,
    done_at INTEGER,
    ok INTEGER,
    output TEXT
);
CREATE TABLE IF NOT EXISTS firmware (
    sha256 TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    size INTEGER NOT NULL,
    uploaded_at INTEGER NOT NULL,
    uploaded_by TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS profiles (
    id TEXT PRIMARY KEY,
    body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY,
    username TEXT NOT NULL UNIQUE,
    pw_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    token TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS networks (
    cidr TEXT PRIMARY KEY,
    label TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS blocked (
    serial TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS device_access (
    device_id INTEGER PRIMARY KEY REFERENCES devices(id) ON DELETE CASCADE,
    mode TEXT NOT NULL DEFAULT 'site',
    user TEXT NOT NULL DEFAULT '',
    pw_hash TEXT NOT NULL DEFAULT '',
    keys TEXT NOT NULL DEFAULT '',
    host_key TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS last_heard (
    id INTEGER PRIMARY KEY,
    device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    call_key TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    mode TEXT NOT NULL,
    slot INTEGER,
    src_id INTEGER NOT NULL,
    src_info TEXT NOT NULL DEFAULT '',
    dst_id INTEGER NOT NULL,
    grp INTEGER NOT NULL DEFAULT 1,
    duration REAL,
    ber REAL,
    loss REAL,
    rssi_min INTEGER,
    rssi_max INTEGER,
    rssi_ave INTEGER,
    outcome TEXT NOT NULL DEFAULT 'end'
);
CREATE UNIQUE INDEX IF NOT EXISTS last_heard_key ON last_heard(device_id, call_key);
CREATE INDEX IF NOT EXISTS last_heard_time ON last_heard(started_at);
CREATE INDEX IF NOT EXISTS last_heard_device ON last_heard(device_id, started_at);
CREATE TABLE IF NOT EXISTS device_log (
    id INTEGER PRIMARY KEY,
    device_id INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    at INTEGER NOT NULL,
    program TEXT NOT NULL,
    line TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS device_log_device ON device_log(device_id, id);
CREATE INDEX IF NOT EXISTS device_log_time ON device_log(at);
CREATE TABLE IF NOT EXISTS boot_log (
    id INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    ip TEXT NOT NULL,
    serial TEXT NOT NULL DEFAULT '',
    via TEXT NOT NULL,
    file TEXT NOT NULL,
    bytes INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    result TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    updated INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS boot_log_time ON boot_log(at);
CREATE TABLE IF NOT EXISTS radioid (
    id INTEGER PRIMARY KEY,
    callsign TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    location TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS device_groups (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    image TEXT,
    notes TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY,
    at INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    detail TEXT NOT NULL
);
"#;

/// Columns added after the first release; `CREATE TABLE IF NOT EXISTS`
/// does not add them to an existing database.
fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    let cols: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('devices')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !cols.iter().any(|c| c == "sd_mode") {
        conn.execute_batch("ALTER TABLE devices ADD COLUMN sd_mode TEXT NOT NULL DEFAULT 'auto';")?;
    }
    if !cols.iter().any(|c| c == "group_id") {
        conn.execute_batch("ALTER TABLE devices ADD COLUMN group_id INTEGER;")?;
    }
    let boot_cols: Vec<String> = conn
        .prepare("SELECT name FROM pragma_table_info('boot_log')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !boot_cols.iter().any(|c| c == "total") {
        conn.execute_batch("ALTER TABLE boot_log ADD COLUMN total INTEGER NOT NULL DEFAULT 0;")?;
    }
    if !boot_cols.iter().any(|c| c == "updated") {
        conn.execute_batch("ALTER TABLE boot_log ADD COLUMN updated INTEGER NOT NULL DEFAULT 0;")?;
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Device {
    pub id: i64,
    pub serial: String,
    pub mac: String,
    pub model: String,
    pub state: String,
    pub fingerprint: String,
    pub first_seen: i64,
    pub last_seen: i64,
    pub last_ip: String,
    pub last_boot: Option<i64>,
    pub config: DeviceConfig,
    pub revision: i64,
    pub image_pin: Option<String>,
    pub sd_include_password: bool,
    pub sd_built_revision: Option<i64>,
    pub sd_built_image: Option<String>,
    pub sd_built_at: Option<i64>,
    pub status: Option<Heartbeat>,
    pub approved_at: Option<i64>,
    pub maint_otp: Option<String>,
    pub maint_until: Option<i64>,
    /// "auto": the Pi may write its own SD card (site settings decide when);
    /// "never": it leaves the card alone.
    pub sd_mode: String,
    /// Device group (sets the boot image for its members).
    pub group_id: Option<i64>,
}

/// A set of devices sharing a boot image (pilot, MMDVM, NanoPi, ...).
#[derive(Debug, Clone)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// Boot image for members without their own pin; `None` = the active
    /// image for each member's role.
    pub image: Option<String>,
    pub notes: String,
}

impl Device {
    pub fn is_pending(&self) -> bool {
        self.state == "pending"
    }
    pub fn is_approved(&self) -> bool {
        self.state == "approved"
    }
    /// Heard from within the online window (see [`set_heartbeat_secs`]).
    pub fn online(&self) -> bool {
        now() - self.last_seen < ONLINE_SECS.load(std::sync::atomic::Ordering::Relaxed)
    }
}

const DEVICE_COLS: &str = "id, serial, mac, model, state, fingerprint, first_seen, last_seen, last_ip, \
    last_boot, config, revision, image_pin, sd_include_password, sd_built_revision, sd_built_image, \
    sd_built_at, status, approved_at, maint_otp, maint_until, sd_mode, group_id";

fn device_from_row(r: &Row) -> rusqlite::Result<Device> {
    let config: String = r.get(10)?;
    let status: Option<String> = r.get(17)?;
    Ok(Device {
        id: r.get(0)?,
        serial: r.get(1)?,
        mac: r.get(2)?,
        model: r.get(3)?,
        state: r.get(4)?,
        fingerprint: r.get(5)?,
        first_seen: r.get(6)?,
        last_seen: r.get(7)?,
        last_ip: r.get(8)?,
        last_boot: r.get(9)?,
        config: serde_json::from_str(&config).unwrap_or_default(),
        revision: r.get(11)?,
        image_pin: r.get(12)?,
        sd_include_password: r.get::<_, i64>(13)? != 0,
        sd_built_revision: r.get(14)?,
        sd_built_image: r.get(15)?,
        sd_built_at: r.get(16)?,
        status: status.and_then(|s| serde_json::from_str(&s).ok()),
        approved_at: r.get(18)?,
        maint_otp: r.get(19)?,
        maint_until: r.get(20)?,
        sd_mode: r.get(21)?,
        group_id: r.get(22)?,
    })
}

#[derive(Debug, Clone)]
pub struct CommandRow {
    pub id: i64,
    pub device_id: i64,
    pub hostname: String,
    pub payload: CommandKind,
    pub created_at: i64,
    pub created_by: String,
    pub delivered_at: Option<i64>,
    pub done_at: Option<i64>,
    pub ok: Option<bool>,
    pub output: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Firmware {
    pub sha256: String,
    pub name: String,
    pub size: i64,
    pub uploaded_at: i64,
    pub uploaded_by: String,
}

#[derive(Debug, Clone)]
pub struct AuditRow {
    pub at: i64,
    pub actor: String,
    pub action: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub pw_hash: String,
    pub created_at: i64,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        Ok(Db(Arc::new(Mutex::new(conn))))
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        migrate(&conn).unwrap();
        Db(Arc::new(Mutex::new(conn)))
    }

    fn c(&self) -> MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` with the connection, for queries that live in other modules.
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>,
    ) -> Result<T> {
        Ok(f(&mut self.c())?)
    }

    // ---- settings ----

    pub fn setting(&self, key: &str) -> Option<String> {
        self.c()
            .query_row("SELECT value FROM settings WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn setting_or(&self, key: &str, default: &str) -> String {
        self.setting(key).unwrap_or_else(|| default.to_string())
    }

    pub fn setting_bool(&self, key: &str, default: bool) -> bool {
        self.setting(key).map(|v| v == "1").unwrap_or(default)
    }

    pub fn setting_i64(&self, key: &str, default: i64) -> i64 {
        self.setting(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.c().execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Compare and replace one setting atomically (a concurrent heartbeat or
    /// admin action may have changed it since it was read).
    pub fn compare_setting(&self, key: &str, before: &str, after: &str) -> Result<bool> {
        Ok(self.c().execute(
            "UPDATE settings SET value=?1 WHERE key=?2 AND value=?3",
            params![after, key, before],
        )? == 1)
    }

    pub fn template(&self) -> DeviceConfig {
        self.setting("template")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn set_template(&self, c: &DeviceConfig) -> Result<()> {
        self.set_setting("template", &serde_json::to_string(c)?)
    }

    // ---- audit ----

    pub fn audit(&self, actor: &str, action: &str, detail: &str) {
        let _ = self.c().execute(
            "INSERT INTO audit(at,actor,action,detail) VALUES(?1,?2,?3,?4)",
            params![now(), actor, action, detail],
        );
        tracing::info!(actor, action, detail, "audit");
    }

    pub fn audit_list(&self, limit: i64) -> Result<Vec<AuditRow>> {
        let c = self.c();
        let mut st =
            c.prepare("SELECT at,actor,action,detail FROM audit ORDER BY id DESC LIMIT ?1")?;
        let rows = st
            .query_map([limit], |r| {
                Ok(AuditRow {
                    at: r.get(0)?,
                    actor: r.get(1)?,
                    action: r.get(2)?,
                    detail: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---- devices ----

    pub fn devices(&self) -> Result<Vec<Device>> {
        let c = self.c();
        let mut st = c.prepare(&format!(
            "SELECT {DEVICE_COLS} FROM devices ORDER BY state DESC, first_seen"
        ))?;
        let rows = st
            .query_map([], device_from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn device(&self, id: i64) -> Result<Option<Device>> {
        Ok(self
            .c()
            .query_row(
                &format!("SELECT {DEVICE_COLS} FROM devices WHERE id=?1"),
                [id],
                device_from_row,
            )
            .optional()?)
    }

    pub fn device_by_serial(&self, serial: &str) -> Result<Option<Device>> {
        Ok(self
            .c()
            .query_row(
                &format!("SELECT {DEVICE_COLS} FROM devices WHERE serial=?1"),
                [serial],
                device_from_row,
            )
            .optional()?)
    }

    pub fn insert_pending(
        &self,
        serial: &str,
        mac: &str,
        model: &str,
        fingerprint: &str,
        ip: &str,
        config: &DeviceConfig,
    ) -> Result<i64> {
        let t = now();
        let c = self.c();
        c.execute(
            "INSERT INTO devices(serial,mac,model,state,fingerprint,first_seen,last_seen,last_ip,config) \
             VALUES(?1,?2,?3,'pending',?4,?5,?5,?6,?7)",
            params![serial, mac, model, fingerprint, t, ip, serde_json::to_string(config)?],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn pending_counts(&self, since: i64) -> Result<(i64, i64)> {
        let c = self.c();
        let total: i64 = c.query_row(
            "SELECT COUNT(*) FROM devices WHERE state='pending'",
            [],
            |r| r.get(0),
        )?;
        let recent: i64 = c.query_row(
            "SELECT COUNT(*) FROM devices WHERE state='pending' AND first_seen>=?1",
            [since],
            |r| r.get(0),
        )?;
        Ok((total, recent))
    }

    pub fn touch_device(&self, id: i64, ip: &str, mac: &str, model: &str) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET last_seen=?2, last_ip=?3, mac=CASE WHEN state='pending' THEN ?4 ELSE mac END, \
             model=CASE WHEN ?5<>'' THEN ?5 ELSE model END WHERE id=?1",
            params![id, now(), ip, mac, model],
        )?;
        Ok(())
    }

    pub fn mark_boot(&self, serial: &str) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET last_boot=?2 WHERE serial=?1",
            params![serial, now()],
        )?;
        Ok(())
    }

    /// Saves the config and bumps the revision so running agents reload it.
    pub fn save_config(
        &self,
        id: i64,
        cfg: &DeviceConfig,
        image_pin: Option<&str>,
        sd_pw: bool,
    ) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET config=?2, revision=revision+1, image_pin=?3, sd_include_password=?4 WHERE id=?1",
            params![id, serde_json::to_string(cfg)?, image_pin, sd_pw as i64],
        )?;
        Ok(())
    }

    /// Stores a value the Pi reported (FlightAware feeder ID) without bumping
    /// the revision, so the Pi does not restart its programs for it.
    pub fn store_reported_config(&self, id: i64, cfg: &DeviceConfig) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET config=?2 WHERE id=?1",
            params![id, serde_json::to_string(cfg)?],
        )?;
        Ok(())
    }

    // ---- device groups ----

    pub fn groups(&self) -> Result<Vec<Group>> {
        let c = self.c();
        let mut st = c.prepare("SELECT id, name, image, notes FROM device_groups ORDER BY name")?;
        let rows = st.query_map([], |r| {
            Ok(Group {
                id: r.get(0)?,
                name: r.get(1)?,
                image: r.get(2)?,
                notes: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn group(&self, id: i64) -> Option<Group> {
        self.groups().ok()?.into_iter().find(|g| g.id == id)
    }

    pub fn add_group(&self, name: &str, notes: &str) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO device_groups(name, notes) VALUES(?1, ?2)",
            params![name, notes],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_group(
        &self,
        id: i64,
        name: &str,
        image: Option<&str>,
        notes: &str,
    ) -> Result<()> {
        self.c().execute(
            "UPDATE device_groups SET name=?2, image=?3, notes=?4 WHERE id=?1",
            params![id, name, image, notes],
        )?;
        Ok(())
    }

    /// Deletes a group; its members keep running, now without a group.
    pub fn delete_group(&self, id: i64) -> Result<()> {
        let c = self.c();
        c.execute("UPDATE devices SET group_id=NULL WHERE group_id=?1", [id])?;
        c.execute("DELETE FROM device_groups WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn set_device_group(&self, device: i64, group: Option<i64>) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET group_id=?2 WHERE id=?1",
            params![device, group],
        )?;
        Ok(())
    }

    pub fn set_state(&self, id: i64, state: &str) -> Result<()> {
        let approved_at = if state == "approved" {
            Some(now())
        } else {
            None
        };
        self.c().execute(
            "UPDATE devices SET state=?2, approved_at=COALESCE(?3, approved_at), revision=revision+1 WHERE id=?1",
            params![id, state, approved_at],
        )?;
        Ok(())
    }

    pub fn delete_device(&self, id: i64) -> Result<()> {
        self.c().execute("DELETE FROM devices WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn set_status(&self, id: i64, hb: &Heartbeat) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET status=?2 WHERE id=?1",
            params![id, serde_json::to_string(hb)?],
        )?;
        Ok(())
    }

    pub fn set_sd_built(&self, id: i64, revision: i64, image: &str) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET sd_built_revision=?2, sd_built_image=?3, sd_built_at=?4 WHERE id=?1",
            params![id, revision, image, now()],
        )?;
        Ok(())
    }

    pub fn set_sd_mode(&self, id: i64, mode: &str) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET sd_mode=?2 WHERE id=?1",
            params![id, mode],
        )?;
        Ok(())
    }

    pub fn set_maintenance(&self, id: i64, otp: Option<&str>, until: Option<i64>) -> Result<()> {
        self.c().execute(
            "UPDATE devices SET maint_otp=?2, maint_until=?3 WHERE id=?1",
            params![id, otp, until],
        )?;
        Ok(())
    }

    // ---- blocking ----

    pub fn is_blocked(&self, serial: &str) -> bool {
        self.c()
            .query_row(
                "SELECT 1 FROM blocked WHERE serial=?1",
                [serial],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub fn block(&self, serial: &str) -> Result<()> {
        self.c().execute(
            "INSERT OR IGNORE INTO blocked(serial,at) VALUES(?1,?2)",
            params![serial, now()],
        )?;
        Ok(())
    }

    pub fn unblock(&self, serial: &str) -> Result<()> {
        self.c()
            .execute("DELETE FROM blocked WHERE serial=?1", [serial])?;
        Ok(())
    }

    pub fn blocked(&self) -> Result<Vec<(String, i64)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT serial, at FROM blocked ORDER BY at DESC")?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---- networks ----

    pub fn networks(&self) -> Result<Vec<(String, String)>> {
        let c = self.c();
        let mut st = c.prepare("SELECT cidr, label FROM networks ORDER BY cidr")?;
        let rows = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn add_network(&self, cidr: &str, label: &str) -> Result<()> {
        self.c().execute(
            "INSERT INTO networks(cidr,label) VALUES(?1,?2) ON CONFLICT(cidr) DO UPDATE SET label=excluded.label",
            params![cidr, label],
        )?;
        Ok(())
    }

    pub fn remove_network(&self, cidr: &str) -> Result<()> {
        self.c()
            .execute("DELETE FROM networks WHERE cidr=?1", [cidr])?;
        Ok(())
    }

    // ---- commands ----

    pub fn queue_command(&self, device_id: i64, kind: &CommandKind, by: &str) -> Result<i64> {
        let c = self.c();
        c.execute(
            "INSERT INTO commands(device_id,payload,created_at,created_by) VALUES(?1,?2,?3,?4)",
            params![device_id, serde_json::to_string(kind)?, now(), by],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn has_pending_commands(&self, device_id: i64) -> Result<bool> {
        Ok(self.c().query_row(
            "SELECT EXISTS(SELECT 1 FROM commands WHERE device_id=?1 AND delivered_at IS NULL AND created_at>=?2)",
            params![device_id, now() - 600], |r| r.get(0),
        )?)
    }

    /// Commands not yet delivered, oldest first; marks them delivered.
    /// Commands older than 10 minutes are dropped instead of delivered late.
    pub fn take_commands(&self, device_id: i64) -> Result<Vec<Command>> {
        let c = self.c();
        let t = now();
        c.execute(
            "UPDATE commands SET done_at=?2, ok=0, output='expired before delivery' \
             WHERE device_id=?1 AND delivered_at IS NULL AND created_at < ?3",
            params![device_id, t, t - 600],
        )?;
        let mut st = c.prepare(
            "SELECT id, payload FROM commands WHERE device_id=?1 AND delivered_at IS NULL ORDER BY id",
        )?;
        let rows: Vec<(i64, String)> = st
            .query_map([device_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(st);
        let mut out = Vec::new();
        for (id, payload) in rows {
            c.execute(
                "UPDATE commands SET delivered_at=?2 WHERE id=?1",
                params![id, t],
            )?;
            if let Ok(kind) = serde_json::from_str::<CommandKind>(&payload) {
                out.push(Command { id, kind });
            }
        }
        Ok(out)
    }

    pub fn finish_command(&self, device_id: i64, id: i64, ok: bool, output: &str) -> Result<()> {
        let out: String = output.chars().take(8000).collect();
        self.c().execute(
            "UPDATE commands SET done_at=?3, ok=?4, output=?5 WHERE id=?1 AND device_id=?2",
            params![id, device_id, now(), ok as i64, out],
        )?;
        Ok(())
    }

    pub fn commands(&self, device_id: Option<i64>, limit: i64) -> Result<Vec<CommandRow>> {
        let c = self.c();
        let mut st = c.prepare(
            "SELECT c.id, c.device_id, d.config, c.payload, c.created_at, c.created_by, c.delivered_at, \
             c.done_at, c.ok, c.output FROM commands c JOIN devices d ON d.id=c.device_id \
             WHERE (?1 IS NULL OR c.device_id=?1) ORDER BY c.id DESC LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![device_id, limit], |r| {
                let cfg: String = r.get(2)?;
                let payload: String = r.get(3)?;
                Ok(CommandRow {
                    id: r.get(0)?,
                    device_id: r.get(1)?,
                    hostname: serde_json::from_str::<DeviceConfig>(&cfg)
                        .map(|c| c.hostname)
                        .unwrap_or_default(),
                    payload: serde_json::from_str(&payload).unwrap_or(CommandKind::RestartModes),
                    created_at: r.get(4)?,
                    created_by: r.get(5)?,
                    delivered_at: r.get(6)?,
                    done_at: r.get(7)?,
                    ok: r.get::<_, Option<i64>>(8)?.map(|v| v != 0),
                    output: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    // ---- firmware and profiles ----

    pub fn add_firmware(&self, sha: &str, name: &str, size: i64, by: &str) -> Result<()> {
        self.c().execute(
            "INSERT INTO firmware(sha256,name,size,uploaded_at,uploaded_by) VALUES(?1,?2,?3,?4,?5) \
             ON CONFLICT(sha256) DO UPDATE SET name=excluded.name",
            params![sha, name, size, now(), by],
        )?;
        Ok(())
    }

    pub fn firmware(&self) -> Result<Vec<Firmware>> {
        let c = self.c();
        let mut st = c.prepare("SELECT sha256,name,size,uploaded_at,uploaded_by FROM firmware ORDER BY uploaded_at DESC")?;
        let rows = st
            .query_map([], |r| {
                Ok(Firmware {
                    sha256: r.get(0)?,
                    name: r.get(1)?,
                    size: r.get(2)?,
                    uploaded_at: r.get(3)?,
                    uploaded_by: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn delete_firmware(&self, sha: &str) -> Result<()> {
        self.c()
            .execute("DELETE FROM firmware WHERE sha256=?1", [sha])?;
        Ok(())
    }

    pub fn custom_profiles(&self) -> Result<Vec<BoardProfile>> {
        let c = self.c();
        let mut st = c.prepare("SELECT body FROM profiles ORDER BY id")?;
        let rows: Vec<String> = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|b| serde_json::from_str(&b).ok())
            .collect())
    }

    pub fn save_profile(&self, p: &BoardProfile) -> Result<()> {
        self.c().execute(
            "INSERT INTO profiles(id,body) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            params![p.id, serde_json::to_string(p)?],
        )?;
        Ok(())
    }

    pub fn delete_profile(&self, id: &str) -> Result<()> {
        self.c().execute("DELETE FROM profiles WHERE id=?1", [id])?;
        Ok(())
    }

    /// Built-in plus custom profiles. A custom profile with a built-in id replaces it.
    pub fn all_profiles(&self) -> Vec<BoardProfile> {
        let mut all = dmrboot_core::profiles::builtin();
        for p in self.custom_profiles().unwrap_or_default() {
            all.retain(|b| b.id != p.id);
            all.push(p);
        }
        all
    }

    // ---- users and sessions ----

    pub fn user_count(&self) -> Result<i64> {
        Ok(self
            .c()
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?)
    }

    pub fn users(&self) -> Result<Vec<User>> {
        let c = self.c();
        let mut st =
            c.prepare("SELECT id,username,pw_hash,created_at FROM users ORDER BY username")?;
        let rows = st
            .query_map([], |r| {
                Ok(User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    pw_hash: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn user_by_name(&self, name: &str) -> Result<Option<User>> {
        Ok(self
            .c()
            .query_row(
                "SELECT id,username,pw_hash,created_at FROM users WHERE username=?1",
                [name],
                |r| {
                    Ok(User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        pw_hash: r.get(2)?,
                        created_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn add_user(&self, name: &str, pw_hash: &str) -> Result<()> {
        self.c().execute(
            "INSERT INTO users(username,pw_hash,created_at) VALUES(?1,?2,?3)",
            params![name, pw_hash, now()],
        )?;
        Ok(())
    }

    pub fn set_password(&self, id: i64, pw_hash: &str) -> Result<()> {
        let c = self.c();
        c.execute(
            "UPDATE users SET pw_hash=?2 WHERE id=?1",
            params![id, pw_hash],
        )?;
        c.execute("DELETE FROM sessions WHERE user_id=?1", [id])?;
        Ok(())
    }

    pub fn delete_user(&self, id: i64) -> Result<()> {
        self.c().execute("DELETE FROM users WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn create_session(&self, token: &str, user_id: i64, ttl: i64) -> Result<()> {
        let c = self.c();
        c.execute("DELETE FROM sessions WHERE expires_at < ?1", [now()])?;
        c.execute(
            "INSERT INTO sessions(token,user_id,expires_at) VALUES(?1,?2,?3)",
            params![token, user_id, now() + ttl],
        )?;
        Ok(())
    }

    pub fn session_user(&self, token: &str) -> Option<User> {
        self.c()
            .query_row(
                "SELECT u.id,u.username,u.pw_hash,u.created_at FROM sessions s JOIN users u ON u.id=s.user_id \
                 WHERE s.token=?1 AND s.expires_at > ?2",
                params![token, now()],
                |r| Ok(User { id: r.get(0)?, username: r.get(1)?, pw_hash: r.get(2)?, created_at: r.get(3)? }),
            )
            .optional()
            .ok()
            .flatten()
    }

    pub fn delete_session(&self, token: &str) {
        let _ = self
            .c()
            .execute("DELETE FROM sessions WHERE token=?1", [token]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_lifecycle_and_commands() {
        let db = Db::memory();
        let id = db
            .insert_pending(
                "9f3a21c7",
                "dc:a6:32:00:12:ab",
                "pi4",
                "7K4-Q2M",
                "198.51.100.24",
                &DeviceConfig::default(),
            )
            .unwrap();
        let d = db.device_by_serial("9f3a21c7").unwrap().unwrap();
        assert!(d.is_pending());
        assert_eq!(d.revision, 1);

        db.set_state(id, "approved").unwrap();
        let d = db.device(id).unwrap().unwrap();
        assert!(d.is_approved());
        assert_eq!(d.revision, 2);

        let cid = db
            .queue_command(id, &CommandKind::RestartModes, "admin")
            .unwrap();
        let cmds = db.take_commands(id).unwrap();
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].id, cid);
        assert!(db.take_commands(id).unwrap().is_empty());
        db.finish_command(id, cid, true, "done").unwrap();
        assert_eq!(db.commands(Some(id), 10).unwrap()[0].ok, Some(true));
    }

    #[test]
    fn settings_round_trip() {
        let db = Db::memory();
        assert!(db.setting("x").is_none());
        db.set_setting("x", "1").unwrap();
        assert!(db.setting_bool("x", false));
        db.set_setting("x", "0").unwrap();
        assert!(!db.setting_bool("x", true));
    }
}
