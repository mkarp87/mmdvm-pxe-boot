//! Messages between the agent on the Pi and the boot server's agent API.

use serde::{Deserialize, Serialize};

use crate::model::{DeviceConfig, Mode};
use crate::profiles::FlashMethod;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BootSource {
    Network,
    Sd,
    #[default]
    Unknown,
}

impl BootSource {
    pub fn label(self) -> &'static str {
        match self {
            BootSource::Network => "Network",
            BootSource::Sd => "SD card",
            BootSource::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    Server,
    SdCard,
    #[default]
    None,
}

/// Sent by the agent on every config poll. Also creates a pending entry for an
/// unknown serial (keyless enrollment).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Hello {
    pub serial: String,
    pub mac: String,
    pub model: String,
    pub image_version: String,
    pub boot_source: BootSource,
    /// SD card slot this boot came from ('a' or 'b'); none for network boots.
    #[serde(default)]
    pub boot_slot: Option<char>,
    /// Optional site-wide shared key, only checked when the server requires one.
    #[serde(default)]
    pub enroll_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Pending,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigReply {
    pub state: DeviceState,
    pub fingerprint: String,
    /// Present only when approved.
    pub config: Option<DeviceConfig>,
    /// Bumped whenever the admin changes the device's config.
    pub revision: i64,
    /// Seconds the agent should wait before polling again while pending.
    pub retry_after: u64,
    /// SSH and console login for this Pi, when enabled. Approved devices only.
    #[serde(default)]
    pub ssh: Option<SshLogin>,
    #[serde(default)]
    pub time: TimeInfo,
}

/// Sent to every Pi, approved or not, so its clock is right from the start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TimeInfo {
    /// The server's clock, Unix seconds. The agent steps its clock to this
    /// when its own is clearly unset (no RTC on a Pi).
    pub server_time: u64,
    /// NTP servers to use when the device config names none. `gateway`
    /// means the Pi's default gateway.
    pub ntp: Vec<String>,
}

/// The local login the agent sets up on the Pi (console and SSH).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SshLogin {
    pub user: String,
    /// SHA-512 crypt (`$6$...`) hash, or empty for key-only login.
    #[serde(default)]
    pub password_hash: String,
    /// OpenSSH public key lines.
    #[serde(default)]
    pub authorized_keys: Vec<String>,
    /// Dropbear ed25519 host key file, base64. Kept on the server so the
    /// key survives reboots of the RAM-only OS.
    pub host_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Linked,
    Reconnecting,
    Down,
    #[default]
    Starting,
    Disabled,
}

impl LinkState {
    pub fn label(self) -> &'static str {
        match self {
            LinkState::Linked => "Linked",
            LinkState::Reconnecting => "Reconnecting",
            LinkState::Down => "Down",
            LinkState::Starting => "Starting",
            LinkState::Disabled => "Off",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeStatus {
    pub mode: Mode,
    pub link: LinkState,
    /// Unix seconds of the last state change.
    pub since: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Health {
    pub uptime_secs: u64,
    pub cpu_temp_c: Option<f32>,
    /// Raw value of the firmware's get_throttled flags, if readable.
    pub throttled: Option<u32>,
    pub mem_total_kb: u64,
    pub mem_available_kb: u64,
    /// Where the clock came from: "ntp <server>", "boot server", or "unset".
    #[serde(default)]
    pub time_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Heartbeat {
    pub hello: Hello,
    pub hostname: String,
    pub address: String,
    pub config_source: ConfigSource,
    pub config_revision: i64,
    pub modes: Vec<ModeStatus>,
    pub modem_info: String,
    #[serde(default)]
    pub modem_uart: String,
    pub health: Health,
    pub last_heard: Vec<String>,
    pub log_tail: Vec<String>,
    pub results: Vec<CommandResult>,
    pub maintenance_open: bool,
    #[serde(default)]
    pub sd: SdStatus,
    /// FlightAware feeder ID that PiAware was given (FlightAware role).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feeder_id: Option<String>,
    /// Read-only bootloader EEPROM status on Pi 4 and Pi 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eeprom: Option<crate::eeprom::EepromStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatReply {
    pub commands: Vec<Command>,
    /// The agent re-fetches its config when this differs from what it runs.
    pub config_revision: i64,
    /// Current SSH and console login; `None` turns SSH off.
    #[serde(default)]
    pub ssh: Option<SshLogin>,
    #[serde(default)]
    pub time: TimeInfo,
    /// What the agent may do with the SD card. Defaults to "nothing".
    #[serde(default)]
    pub sd: SdPolicy,
    /// How often to send the next heartbeat, in seconds. 0 = the built-in 20.
    #[serde(default)]
    pub interval_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Command {
    pub id: i64,
    #[serde(flatten)]
    pub kind: CommandKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommandKind {
    RestartModes,
    Reboot,
    DetectModem,
    Flash {
        profile: String,
        method: FlashMethod,
        /// Modem serial port, from the device config.
        port: String,
        firmware_sha256: String,
        firmware_name: String,
    },
    OpenMaintenance {
        port: u16,
        /// SHA-256 hex of the one-time password; the agent never sees it in clear.
        otp_sha256: String,
        /// Unix seconds when the page closes on its own.
        until: u64,
        /// The device's board profile, for flashing from the maintenance page.
        profile: String,
        method: FlashMethod,
    },
    CloseMaintenance,
    /// Update this Pi's SD card now, if the card is blank or one this
    /// system wrote. Never touches a card with other content. Skips the
    /// waits; on a Pi booted from its card this tries the server's image.
    /// `full` rewrites the whole card (both slots and the boot firmware).
    WriteSdCard {
        #[serde(default)]
        full: bool,
    },
    /// Look for an SD card now: re-initialise the card controller (the slot
    /// has no card-detect switch) and report what is found.
    ScanSdCard,
    /// Write the image this Pi is running into one slot of its card
    /// (`"a"` or `"b"`), and optionally make that slot the main one. Never
    /// touches the slot the Pi booted from.
    WriteSdSlot {
        slot: String,
        make_main: bool,
    },
    /// Pi 4/5: put the staged bootloader update (recovery.bin, pieeprom.upd,
    /// pieeprom.sig) on the SD card's boot partition. The bootloader applies
    /// it on the next boot; nothing is flashed or rebooted by this command.
    StageEeprom {
        recovery_sha256: String,
        image_sha256: String,
        sig_sha256: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    pub id: i64,
    pub ok: bool,
    pub output: String,
}

/// `enroll.json` on an SD card's boot partition (universal or per-device).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EnrollFile {
    pub server_url: String,
    #[serde(default)]
    pub enroll_key: String,
}

/// `device.json` on a per-device SD card.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceFile {
    pub serial: String,
    pub revision: i64,
    pub config: DeviceConfig,
    /// The login, so SSH works when the Pi starts from its card offline.
    #[serde(default)]
    pub ssh: Option<SshLogin>,
}

/// One RF transmission heard by the modem. Sent when it starts (`active`) and
/// again when it ends; the server keeps one row per `key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Call {
    /// Unique per call on this Pi (boot id + counter).
    pub key: String,
    /// "DMR" or "P25".
    pub mode: String,
    /// Unix seconds.
    pub started_at: u64,
    #[serde(default)]
    pub slot: Option<u8>,
    pub src_id: u32,
    /// Callsign as MMDVM-Host knows it (often just the ID again).
    #[serde(default)]
    pub src_info: String,
    pub dst_id: u32,
    pub group: bool,
    /// active, end, lost or rejected.
    pub outcome: String,
    #[serde(default)]
    pub duration: Option<f32>,
    /// Percent.
    #[serde(default)]
    pub ber: Option<f32>,
    /// Percent of frames lost (network calls only; usually empty for RF).
    #[serde(default)]
    pub loss: Option<f32>,
    #[serde(default)]
    pub rssi: Option<Rssi>,
}

/// dBm, as MMDVM-Host reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rssi {
    pub min: i32,
    pub max: i32,
    pub ave: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    /// Unix seconds when the agent saw the line.
    pub at: u64,
    /// MMDVM-Host, DMRGateway, P25Gateway or agent.
    pub program: String,
    pub line: String,
}

/// Uploaded by the agent every few seconds while it has something new.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StreamBatch {
    pub serial: String,
    pub mac: String,
    #[serde(default)]
    pub calls: Vec<Call>,
    #[serde(default)]
    pub logs: Vec<LogLine>,
    /// Log lines dropped on the Pi because the server was unreachable too long.
    #[serde(default)]
    pub dropped_logs: u64,
}

/// A last-heard row as the server returns it, with the callsign looked up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeardRow {
    pub started_at: u64,
    pub mode: String,
    pub slot: Option<u8>,
    pub src_id: u32,
    pub callsign: String,
    pub name: String,
    pub dst_id: u32,
    pub group: bool,
    pub outcome: String,
    pub duration: Option<f32>,
    pub ber: Option<f32>,
    pub loss: Option<f32>,
    pub rssi_ave: Option<i32>,
}

// ---------------- SD card provisioning ----------------

/// Volume label of every card this system writes. Only such cards (and
/// blank ones) are ever written by the agent.
pub const SD_LABEL: &str = "DMRBOOT";

/// `card.json` on every SD image: what is on the card.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct CardInfo {
    /// Empty for a universal card.
    pub serial: String,
    /// The image in the main slot.
    pub image_version: String,
    /// Device config revision baked in (0 for a universal card).
    pub revision: i64,
    pub built_at: i64,
    pub password_included: bool,
    /// 2 for a card with two image slots; 0 for an older single-image card.
    pub layout: u32,
    /// "a" or "b": the slot that boots normally. On the card this is
    /// `slot.txt`, which wins if the two disagree.
    pub main: String,
    /// Image version in each slot; empty when the slot is empty.
    pub slot_a: String,
    pub slot_b: String,
    /// A new image being tried in the other slot.
    pub trial: Option<SdTrial>,
    /// Images that failed a trial on this card; not tried again on their own.
    pub failed: Vec<String>,
    /// Boot order written to the card's U-Boot settings.
    #[serde(default)]
    pub boot_order: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct SdTrial {
    pub slot: String,
    pub image: String,
    pub started_at: i64,
}

impl CardInfo {
    pub fn main_slot(&self) -> char {
        if self.main == "b" {
            'b'
        } else {
            'a'
        }
    }
    pub fn slot_image(&self, slot: char) -> &str {
        if slot == 'b' {
            &self.slot_b
        } else {
            &self.slot_a
        }
    }
    pub fn set_slot_image(&mut self, slot: char, image: &str) {
        if slot == 'b' {
            self.slot_b = image.to_string();
        } else {
            self.slot_a = image.to_string();
        }
    }
    /// The slot holding `image`, if any.
    pub fn slot_with(&self, image: &str) -> Option<char> {
        if image.is_empty() {
            None
        } else if self.slot_a == image {
            Some('a')
        } else if self.slot_b == image {
            Some('b')
        } else {
            None
        }
    }
}

/// Sent by the server with every heartbeat reply.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct SdPolicy {
    /// Install onto a blank card.
    pub write_blank: bool,
    /// Rewrite a DMRBOOT card when the running image or the settings are newer.
    pub auto_update: bool,
    /// The running image and settings must have been healthy this long.
    pub settle_secs: u64,
    /// Pi 4/5 booted from the card: try the server's image (`target_image`)
    /// from the spare slot, falling back on its own if it fails.
    pub auto_trial: bool,
    /// The image this Pi should run (its pin, or the active image).
    pub target_image: String,
    /// Put the master password on the card.
    pub include_password: bool,
    /// Keep a copy of the running image in the spare slot as a backup.
    pub mirror_spare: bool,
    /// Pi 3B+: put U-Boot on the card (when the image has one), so the card
    /// tries the network first and falls back to its slots.
    #[serde(default)]
    pub uboot: bool,
    /// The card's U-Boot boot order for this Pi (its own, or the site's).
    #[serde(default)]
    pub boot_order: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SdState {
    /// No card in the slot.
    #[default]
    None,
    /// No partition table, or an empty one.
    Blank,
    /// A card this system wrote (DMRBOOT label).
    Managed,
    /// Anything else. Never written.
    Other,
    Writing,
    /// Running a new image from the spare slot, not yet kept.
    Trying,
    Failed,
}

impl SdState {
    pub fn label(self) -> &'static str {
        match self {
            SdState::None => "No card",
            SdState::Blank => "Blank card",
            SdState::Managed => "DMRBOOT card",
            SdState::Other => "Other content (not touched)",
            SdState::Writing => "Writing",
            SdState::Trying => "Trying a new image",
            SdState::Failed => "Write failed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SdStatus {
    pub state: SdState,
    pub size_bytes: u64,
    pub card: Option<CardInfo>,
    /// Why the card is not being updated, or what went wrong.
    pub message: String,
    pub last_write: Option<u64>,
    pub progress_pct: Option<u8>,
    /// Slot the Pi booted from, when it booted from the card.
    pub booted_slot: String,
    /// Stable health event code and detail, retained until the next state change.
    pub reliability: String,
}
