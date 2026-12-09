//! State shared between the agent's threads, plus the in-RAM log ring.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use dmrboot_core::wire::{
    Call, CommandResult, ConfigSource, LinkState, LogLine, SdPolicy, SdStatus, SshLogin,
};
use dmrboot_core::{DeviceConfig, Mode};

use crate::sys::{now, Identity};

/// Lines kept for the local status page.
pub const LOG_LINES: usize = 200;
/// Upload queue limits; only fill while the server is unreachable.
pub const OUTBOX_LOGS: usize = 1000;
pub const OUTBOX_CALLS: usize = 200;
/// RF calls kept locally for the status page when the server can't answer.
pub const RECENT_CALLS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enrollment {
    Contacting,
    Pending,
    Approved,
    Rejected,
    Offline,
}

impl Enrollment {
    pub fn label(self) -> &'static str {
        match self {
            Enrollment::Contacting => "Contacting the boot server",
            Enrollment::Pending => "Waiting for approval",
            Enrollment::Approved => "Approved",
            Enrollment::Rejected => "Rejected by the boot server",
            Enrollment::Offline => "Boot server unreachable",
        }
    }
}

pub struct Maintenance {
    pub port: u16,
    pub otp_sha256: String,
    pub until: u64,
    pub profile: String,
    pub method: dmrboot_core::profiles::FlashMethod,
}

pub struct Inner {
    pub id: Identity,
    pub fingerprint: String,
    pub server_url: String,
    pub enroll_key: String,
    pub enrollment: Enrollment,
    pub config: Option<DeviceConfig>,
    pub revision: i64,
    pub config_source: ConfigSource,
    /// Bumped whenever the running config changes; the supervisor restarts on change.
    pub generation: u64,
    /// While true the supervisor keeps all mode programs stopped (flashing).
    pub paused: bool,
    pub links: HashMap<Mode, (LinkState, u64)>,
    pub log: VecDeque<String>,
    /// Most recent RF calls, newest first (fallback for the status page).
    pub recent_calls: VecDeque<Call>,
    pub outbox_calls: VecDeque<Call>,
    pub outbox_logs: VecDeque<LogLine>,
    pub dropped_logs: u64,
    /// Site NTP list from the server ("gateway" = default gateway).
    pub ntp_site: Vec<String>,
    /// Where the clock came from, for the status pages.
    pub time_source: String,
    /// The login currently set up on this Pi.
    pub ssh: Option<SshLogin>,
    pub modem_info: String,
    pub modem_uart: String,
    pub results: Vec<CommandResult>,
    pub maintenance: Option<Maintenance>,
    pub last_server_contact: u64,
    /// What is in the SD slot (written by the sd thread).
    pub sd: SdStatus,
    /// SD rules from the server's last heartbeat reply.
    pub sd_policy: Option<SdPolicy>,
    /// "Update SD card now": the command id and whether to rewrite the
    /// whole card, taken by the sd thread.
    pub sd_request: Option<(i64, bool)>,
    /// "Write to slot A/B": (command id, slot, make it the main slot).
    pub sd_slot_request: Option<(i64, char, bool)>,
    /// Staged EEPROM update to put on the card: (command id, recovery, image, sig SHA-256).
    pub sd_eeprom_request: Option<(i64, [String; 3])>,
    /// "Scan for SD card" (command id; 0 from the maintenance page).
    pub sd_scan_request: Option<i64>,
}

#[derive(Clone)]
pub struct Shared(Arc<Mutex<Inner>>);

impl Shared {
    pub fn new(id: Identity, server_url: String, enroll_key: String) -> Self {
        let fingerprint = dmrboot_core::fingerprint(&id.serial);
        Shared(Arc::new(Mutex::new(Inner {
            id,
            fingerprint,
            server_url,
            enroll_key,
            enrollment: Enrollment::Contacting,
            config: None,
            revision: 0,
            config_source: ConfigSource::None,
            generation: 0,
            paused: false,
            links: HashMap::new(),
            log: VecDeque::with_capacity(LOG_LINES),
            recent_calls: VecDeque::new(),
            outbox_calls: VecDeque::new(),
            outbox_logs: VecDeque::new(),
            dropped_logs: 0,
            ntp_site: Vec::new(),
            time_source: String::new(),
            ssh: None,
            modem_info: String::new(),
            modem_uart: String::new(),
            results: Vec::new(),
            maintenance: None,
            last_server_contact: 0,
            sd: SdStatus::default(),
            sd_policy: None,
            sd_request: None,
            sd_slot_request: None,
            sd_eeprom_request: None,
            sd_scan_request: None,
        })))
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a line to the RAM log (and stderr, which goes to the console),
    /// and queues it for upload to the server.
    pub fn log(&self, program: &str, line: impl Into<String>) {
        let line = line.into();
        eprintln!("{line}");
        let mut g = self.lock();
        if g.log.len() >= LOG_LINES {
            g.log.pop_front();
        }
        g.log.push_back(line.clone());
        if g.outbox_logs.len() >= OUTBOX_LOGS {
            g.outbox_logs.pop_front();
            g.dropped_logs += 1;
        }
        g.outbox_logs.push_back(LogLine {
            at: now(),
            program: program.to_string(),
            line,
        });
    }

    pub fn agent_log(&self, msg: impl AsRef<str>) {
        self.log("agent", format!("A: {} agent: {}", clock(), msg.as_ref()));
    }

    /// Records a call update for upload and for the local fallback list.
    pub fn record_call(&self, c: Call) {
        let mut g = self.lock();
        if let Some(pos) = g.recent_calls.iter().position(|r| r.key == c.key) {
            g.recent_calls.remove(pos);
        }
        g.recent_calls.push_front(c.clone());
        g.recent_calls.truncate(RECENT_CALLS);
        // Replace a queued update for the same call rather than adding another.
        if let Some(q) = g.outbox_calls.iter_mut().find(|q| q.key == c.key) {
            *q = c;
        } else {
            if g.outbox_calls.len() >= OUTBOX_CALLS {
                g.outbox_calls.pop_front();
            }
            g.outbox_calls.push_back(c);
        }
    }

    pub fn set_link(&self, mode: Mode, link: LinkState) {
        let mut g = self.lock();
        let changed = g.links.get(&mode).map(|(l, _)| *l != link).unwrap_or(true);
        if changed {
            g.links.insert(mode, (link, now()));
        }
    }

    pub fn push_result(&self, id: i64, ok: bool, output: String) {
        self.lock().results.push(CommandResult { id, ok, output });
    }
}

/// UTC wall clock as HH:MM:SS (the Pi has no RTC; this is right once NTP syncs).
pub fn clock() -> String {
    let t = now() % 86_400;
    format!("{:02}:{:02}:{:02}", t / 3600, (t % 3600) / 60, t % 60)
}
