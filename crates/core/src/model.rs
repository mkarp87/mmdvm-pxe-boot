//! The per-device configuration. The server stores it as JSON, sends it to the
//! agent, and bakes it onto per-device SD images (`device.json`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PiModel {
    Pi3BPlus,
    #[default]
    Pi4,
    Pi5,
    Zero2W,
    Unknown,
}

impl PiModel {
    /// Map the string from `/proc/device-tree/model` (or what the agent reports).
    pub fn from_model_string(s: &str) -> Self {
        let s = s.to_ascii_lowercase();
        if s.contains("zero 2") || s == "zero2w" {
            PiModel::Zero2W
        } else if s.contains("pi 5") || s == "pi5" {
            PiModel::Pi5
        } else if s.contains("pi 4") || s.contains("pi 400") || s == "pi4" {
            PiModel::Pi4
        } else if s.contains("pi 3") || s == "pi3bplus" {
            PiModel::Pi3BPlus
        } else {
            PiModel::Unknown
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PiModel::Pi3BPlus => "Pi 3B+",
            PiModel::Pi4 => "Pi 4",
            PiModel::Pi5 => "Pi 5",
            PiModel::Zero2W => "Pi Zero 2 W",
            PiModel::Unknown => "Unknown",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PiModel::Pi3BPlus => "pi3bplus",
            PiModel::Pi4 => "pi4",
            PiModel::Pi5 => "pi5",
            PiModel::Zero2W => "zero2w",
            PiModel::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "pi3bplus" => PiModel::Pi3BPlus,
            "pi4" => PiModel::Pi4,
            "pi5" => PiModel::Pi5,
            "zero2w" => PiModel::Zero2W,
            other => PiModel::from_model_string(other),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct DeviceConfig {
    pub hostname: String,
    pub network: NetworkConfig,
    pub modem: ModemConfig,
    pub general: GeneralConfig,
    pub dmr: DmrConfig,
    pub p25: P25Config,
    pub dstar: DStarConfig,
    pub nxdn: NxdnConfig,
    pub display: DisplayConfig,
    /// What this Pi does. The image holds every program; the role picks which run.
    pub role: DeviceRole,
    pub analog_endpoint: AnalogEndpointConfig,
    pub adsb: AdsbConfig,
    pub flightaware: FlightAwareConfig,
    pub meshcore: MeshcoreConfig,
    pub camwall: crate::camwall::CameraWallConfig,
    /// Pi 3B+ card boot order ("net,main,spare"); empty uses the site default.
    pub boot_order: String,
    /// `salt$hash` of the password for the Pi's own admin page (SD card
    /// update); empty = that page is off, except that a camera viewer then
    /// uses its camera page password. See [`crate::camwall::hash_password`].
    pub admin_password: String,
}

/// What a Pi runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// MMDVM-Host with DMR and P25 gateways (the original job).
    #[default]
    Mmdvm,
    /// The analog-system-endpoint app linking analog repeaters to a DMR Master.
    AnalogEndpoint,
    /// An ADS-B receiver (readsb) feeding aggregators.
    Adsb,
    /// FlightAware's PiAware with dump1090-fa (needs an image built with it).
    FlightAware,
    /// A screen showing MeshCore messages from a RemoteTerm server.
    MeshcoreDisplay,
    /// RTSP cameras on the screen (viewpie).
    CameraWall,
}

impl DeviceRole {
    pub fn label(self) -> &'static str {
        match self {
            DeviceRole::Mmdvm => "MMDVM hotspot or repeater (DMR, P25)",
            DeviceRole::AnalogEndpoint => "Analog repeater endpoint",
            DeviceRole::Adsb => "ADS-B receiver (readsb, open aggregators)",
            DeviceRole::FlightAware => "FlightAware PiAware",
            DeviceRole::MeshcoreDisplay => "MeshCore message display",
            DeviceRole::CameraWall => "Unifi Camera Viewer",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceRole::Mmdvm => "mmdvm",
            DeviceRole::AnalogEndpoint => "analog_endpoint",
            DeviceRole::Adsb => "adsb",
            DeviceRole::FlightAware => "flightaware",
            DeviceRole::MeshcoreDisplay => "meshcore_display",
            DeviceRole::CameraWall => "camera_wall",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mmdvm" => Some(DeviceRole::Mmdvm),
            "analog_endpoint" => Some(DeviceRole::AnalogEndpoint),
            "adsb" => Some(DeviceRole::Adsb),
            "flightaware" => Some(DeviceRole::FlightAware),
            "meshcore_display" => Some(DeviceRole::MeshcoreDisplay),
            "camera_wall" => Some(DeviceRole::CameraWall),
            _ => None,
        }
    }
}

/// How the MeshCore display reaches RemoteTerm.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MeshcoreConfig {
    /// For example `https://192.0.2.10:8000`.
    pub url: String,
    /// RemoteTerm's optional login.
    pub username: String,
    pub password: String,
    /// SHA-256 fingerprint of RemoteTerm's certificate (for a local one).
    pub fingerprint: String,
    /// Accept any certificate. The connection is then not authenticated.
    pub insecure: bool,
    pub show_direct: bool,
    /// IANA time zone for the clock; empty = RemoteTerm's own.
    pub timezone: String,
    /// Size of the message text: "normal", "small" or "smaller".
    pub text_size: String,
    /// How many minutes of channel activity the left panel counts.
    pub activity_minutes: u32,
}

impl Default for MeshcoreConfig {
    fn default() -> Self {
        MeshcoreConfig {
            url: String::new(),
            username: String::new(),
            password: String::new(),
            fingerprint: String::new(),
            insecure: false,
            show_direct: true,
            timezone: String::new(),
            text_size: "normal".into(),
            activity_minutes: 15,
        }
    }
}

/// The analog endpoint keeps its own TOML (ports, links, patches); the admin
/// UI stores it as text and the Pi writes it into RAM at start.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct AnalogEndpointConfig {
    pub toml: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AdsbConfig {
    pub latitude: f64,
    pub longitude: f64,
    /// Antenna height above sea level in metres.
    pub altitude_m: i32,
    /// RTL-SDR gain in dB; empty = the driver's automatic gain.
    pub gain: String,
    pub ppm: i32,
    /// RTL-SDR index or serial.
    pub device: String,
    pub feed_adsb_lol: bool,
    pub feed_adsb_fi: bool,
    pub feed_airplanes_live: bool,
}

/// PiAware settings. The receiver (antenna position, gain, dongle) comes
/// from [`AdsbConfig`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FlightAwareConfig {
    /// FlightAware feeder ID (a UUID). Empty: PiAware gets one at first
    /// login and the Pi reports it back, so it is kept across reboots.
    pub feeder_id: String,
    pub mlat: bool,
    /// Feed MLAT positions back into the local map.
    pub mlat_results: bool,
}

impl Default for FlightAwareConfig {
    fn default() -> Self {
        FlightAwareConfig {
            feeder_id: String::new(),
            mlat: true,
            mlat_results: true,
        }
    }
}

impl DeviceRole {
    pub const ALL: [DeviceRole; 6] = [
        DeviceRole::Mmdvm,
        DeviceRole::AnalogEndpoint,
        DeviceRole::Adsb,
        DeviceRole::FlightAware,
        DeviceRole::MeshcoreDisplay,
        DeviceRole::CameraWall,
    ];

    /// Roles that serve an aircraft map on [`crate::roles::MAP_PORT`].
    pub fn has_map(self) -> bool {
        matches!(self, DeviceRole::Adsb | DeviceRole::FlightAware)
    }
}

impl Default for AdsbConfig {
    fn default() -> Self {
        AdsbConfig {
            latitude: 0.0,
            longitude: 0.0,
            altitude_m: 0,
            gain: String::new(),
            ppm: 0,
            device: "0".into(),
            feed_adsb_lol: false,
            feed_adsb_fi: false,
            feed_airplanes_live: false,
        }
    }
}

impl DeviceConfig {
    pub fn mode_enabled(&self, m: Mode) -> bool {
        // The other roles keep the MMDVM settings but run no radio modes.
        if self.role != DeviceRole::Mmdvm {
            return false;
        }
        match m {
            Mode::Dmr => self.dmr.enabled,
            Mode::P25 => self.p25.enabled,
            Mode::DStar => self.dstar.enabled,
            Mode::Nxdn => self.nxdn.enabled,
        }
    }

    pub fn enabled_modes(&self) -> Vec<Mode> {
        let mut v = Vec::new();
        if self.role != DeviceRole::Mmdvm {
            return v;
        }
        if self.dmr.enabled {
            v.push(Mode::Dmr);
        }
        if self.p25.enabled {
            v.push(Mode::P25);
        }
        if self.dstar.enabled {
            v.push(Mode::DStar);
        }
        if self.nxdn.enabled {
            v.push(Mode::Nxdn);
        }
        v
    }

    /// A copy with secrets removed, for SD images built without the password
    /// and for anything shown outside the admin UI.
    pub fn without_secrets(&self) -> Self {
        let mut c = self.clone();
        c.dmr.master_password.clear();
        c.meshcore.password.clear();
        c.camwall = crate::camwall::redact(&c.camwall);
        c.network.wifi_psk.clear();
        c.dstar.ircddb_password.clear();
        c.analog_endpoint.toml = crate::roles::redact_secrets(&c.analog_endpoint.toml);
        c
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Dmr,
    P25,
    DStar,
    Nxdn,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Dmr => "DMR",
            Mode::P25 => "P25",
            Mode::DStar => "D-STAR",
            Mode::Nxdn => "NXDN",
        }
    }
}

/// Static addressing. Empty `address` means stay on DHCP.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct NetworkConfig {
    pub address: String,
    pub netmask: String,
    pub gateway: String,
    pub dns: String,
    pub ntp: String,
    /// Wi-Fi, for Pis without a cable. Written onto SD cards.
    pub wifi_ssid: String,
    pub wifi_psk: String,
    /// Two-letter regulatory country code.
    pub wifi_country: String,
}

impl NetworkConfig {
    pub fn is_static(&self) -> bool {
        !self.address.trim().is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModemConnection {
    #[default]
    Gpio,
    Usb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UartOverlay {
    #[default]
    DisableBt,
    MiniuartBt,
    None,
}

impl UartOverlay {
    pub fn as_str(self) -> &'static str {
        match self {
            UartOverlay::DisableBt => "disable-bt",
            UartOverlay::MiniuartBt => "miniuart-bt",
            UartOverlay::None => "none",
        }
    }
}

/// How MMDVM-Host talks to the modem (`Protocol=` in `[Modem]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModemProtocol {
    /// Serial port: a GPIO hat or a USB modem.
    #[default]
    Uart,
    /// I2C bus (some DVMega-style boards).
    I2c,
    /// UDP to a modem on the network.
    Udp,
}

impl ModemProtocol {
    pub fn as_str(self) -> &'static str {
        match self {
            ModemProtocol::Uart => "uart",
            ModemProtocol::I2c => "i2c",
            ModemProtocol::Udp => "udp",
        }
    }
}

/// Per-mode TX levels (`*TXLevel=` in `[Modem]`). `None` leaves the key out,
/// so MMDVM-Host uses the general `TXLevel`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TxLevels {
    pub cw_id: Option<u32>,
    pub dstar: Option<u32>,
    pub dmr: Option<u32>,
    pub ysf: Option<u32>,
    pub p25: Option<u32>,
    pub nxdn: Option<u32>,
    pub pocsag: Option<u32>,
    pub fm: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModemConfig {
    pub connection: ModemConnection,
    pub port: String,
    pub speed: u32,
    pub overlay: UartOverlay,
    /// Board profile id from [`crate::profiles`].
    pub profile: String,
    pub tx_invert: bool,
    pub rx_invert: bool,
    pub ptt_invert: bool,
    pub tx_delay: u32,
    pub rx_offset: i32,
    pub tx_offset: i32,
    pub dmr_delay: u32,
    pub rx_level: u32,
    pub tx_level: u32,
    pub rf_level: u32,
    pub rx_dc_offset: i32,
    pub tx_dc_offset: i32,
    pub protocol: ModemProtocol,
    /// Used when `protocol` is I2C.
    pub i2c_port: String,
    pub i2c_address: u8,
    /// Used when `protocol` is UDP.
    pub modem_address: String,
    pub modem_port: u16,
    pub local_address: String,
    pub local_port: u16,
    pub tx_levels: TxLevels,
    pub use_cos_as_lockout: bool,
    /// Map raw RSSI to dBm with the file shipped in the image.
    pub rssi_mapping: bool,
    pub trace: bool,
    pub debug: bool,
}

impl Default for ModemConfig {
    fn default() -> Self {
        ModemConfig {
            connection: ModemConnection::Gpio,
            port: "auto".into(),
            speed: 115200,
            overlay: UartOverlay::DisableBt,
            profile: "mmdvm_hs_dual_hat".into(),
            tx_invert: true,
            rx_invert: false,
            ptt_invert: false,
            tx_delay: 100,
            rx_offset: 0,
            tx_offset: 0,
            dmr_delay: 0,
            rx_level: 50,
            tx_level: 50,
            rf_level: 100,
            rx_dc_offset: 0,
            tx_dc_offset: 0,
            protocol: ModemProtocol::Uart,
            i2c_port: "/dev/i2c-1".into(),
            i2c_address: 0x22,
            modem_address: "192.168.2.100".into(),
            modem_port: 3334,
            local_address: "192.168.2.1".into(),
            local_port: 3335,
            tx_levels: TxLevels::default(),
            use_cos_as_lockout: false,
            rssi_mapping: false,
            trace: false,
            debug: false,
        }
    }
}

/// Which screen MMDVM-Display drives. The character LCD (HD44780) and OLED
/// drivers need extra libraries and are not in the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DisplayKind {
    /// No screen: MMDVM-Display is not started.
    #[default]
    None,
    Nextion,
    TftSurenoo,
    Lcdproc,
    FrameBuffer,
}

impl DisplayKind {
    pub fn label(self) -> &'static str {
        match self {
            DisplayKind::None => "No screen",
            DisplayKind::Nextion => "Nextion (serial)",
            DisplayKind::TftSurenoo => "Surenoo TFT (serial)",
            DisplayKind::Lcdproc => "LCDproc (network)",
            DisplayKind::FrameBuffer => "Framebuffer (HDMI, DSI, SPI TFT)",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DisplayKind::None => "none",
            DisplayKind::Nextion => "nextion",
            DisplayKind::TftSurenoo => "tft_surenoo",
            DisplayKind::Lcdproc => "lcdproc",
            DisplayKind::FrameBuffer => "framebuffer",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "nextion" => DisplayKind::Nextion,
            "tft_surenoo" => DisplayKind::TftSurenoo,
            "lcdproc" => DisplayKind::Lcdproc,
            "framebuffer" => DisplayKind::FrameBuffer,
            _ => DisplayKind::None,
        }
    }

    /// The name MMDVM-Display uses in `Display=`.
    pub fn driver(self) -> &'static str {
        match self {
            DisplayKind::None => "Dummy",
            DisplayKind::Nextion => "Nextion",
            DisplayKind::TftSurenoo => "TFTSurenoo",
            DisplayKind::Lcdproc => "LCDproc",
            DisplayKind::FrameBuffer => "FrameBuffer",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NextionConfig {
    /// A serial device, or `modem` for a screen wired to the modem's UART.
    pub port: String,
    /// Only used for a screen attached to the Pi.
    pub speed: u32,
    pub brightness: u32,
    pub display_clock: bool,
    pub utc: bool,
    /// 0 = G4KLX, 2 = ON7LDS, 3 = ON7LDS DIY.
    pub screen_layout: u32,
    pub idle_brightness: u32,
    /// Seconds idle before the screen sleeps; 0 = never.
    pub sleep_when_idle: u32,
}

impl Default for NextionConfig {
    fn default() -> Self {
        NextionConfig {
            port: "/dev/ttyUSB0".into(),
            speed: 9600,
            brightness: 50,
            display_clock: true,
            utc: false,
            screen_layout: 2,
            idle_brightness: 20,
            sleep_when_idle: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TftConfig {
    pub port: String,
    pub brightness: u32,
    pub screen_layout: u32,
}

impl Default for TftConfig {
    fn default() -> Self {
        TftConfig {
            port: "/dev/ttyUSB0".into(),
            brightness: 50,
            screen_layout: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct LcdprocConfig {
    pub address: String,
    pub port: u16,
    pub local_port: Option<u16>,
    pub dim_on_idle: bool,
    pub display_clock: bool,
    pub utc: bool,
}

impl Default for LcdprocConfig {
    fn default() -> Self {
        LcdprocConfig {
            address: "localhost".into(),
            port: 13666,
            local_port: None,
            dim_on_idle: false,
            display_clock: true,
            utc: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FrameBufferConfig {
    pub device: String,
    pub brightness: u32,
    pub idle_brightness: u32,
    /// Seconds idle before dimming; 0 = never.
    pub idle_timeout: u32,
    /// Clockwise: 0, 90, 180 or 270.
    pub rotation: u32,
}

impl Default for FrameBufferConfig {
    fn default() -> Self {
        FrameBufferConfig {
            device: "/dev/fb0".into(),
            brightness: 100,
            idle_brightness: 20,
            idle_timeout: 20,
            rotation: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DisplayConfig {
    pub kind: DisplayKind,
    pub temperature_in_f: bool,
    /// strftime formats; empty uses the locale's.
    pub date_format: String,
    pub time_format: String,
    pub nextion: NextionConfig,
    pub tft: TftConfig,
    pub lcdproc: LcdprocConfig,
    pub framebuffer: FrameBufferConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GeneralConfig {
    pub callsign: String,
    pub duplex: bool,
    /// Hz
    pub rx_frequency: u64,
    /// Hz
    pub tx_frequency: u64,
    pub power: u32,
    pub latitude: f64,
    pub longitude: f64,
    pub height: i32,
    pub location: String,
    pub description: String,
    pub url: String,
    pub timeout: u32,
    pub mode_hang: u32,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        GeneralConfig {
            callsign: String::new(),
            duplex: true,
            rx_frequency: 0,
            tx_frequency: 0,
            power: 1,
            latitude: 0.0,
            longitude: 0.0,
            height: 0,
            location: String::new(),
            description: String::new(),
            url: String::new(),
            timeout: 180,
            mode_hang: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DmrConfig {
    pub enabled: bool,
    pub id: u32,
    pub color_code: u8,
    pub master_address: String,
    pub master_port: u16,
    pub master_password: String,
    pub options: String,
    pub slot1: bool,
    pub slot2: bool,
    pub beacons: bool,
    pub embedded_lc_only: bool,
    pub call_hang: u32,
    pub tx_hang: u32,
}

impl Default for DmrConfig {
    fn default() -> Self {
        DmrConfig {
            enabled: true,
            id: 0,
            color_code: 1,
            master_address: String::new(),
            master_port: 62031,
            master_password: String::new(),
            options: String::new(),
            slot1: true,
            slot2: true,
            beacons: false,
            embedded_lc_only: false,
            call_hang: 3,
            tx_hang: 4,
        }
    }
}

/// P25 goes MMDVMHost -> P25Gateway on the Pi -> a reflector (the DMR Master's
/// P25 system). The reflector address/port/talkgroup are written into the
/// gateway's hosts file and set as its static talkgroup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct P25Config {
    pub enabled: bool,
    /// Network Access Code, 0x000-0xFFF.
    pub nac: u16,
    pub talkgroup: u32,
    pub reflector_address: String,
    pub reflector_port: u16,
    pub self_only: bool,
}

impl Default for P25Config {
    fn default() -> Self {
        P25Config {
            enabled: false,
            nac: 0x293,
            talkgroup: 0,
            reflector_address: String::new(),
            reflector_port: 41000,
            self_only: false,
        }
    }
}

/// D-STAR goes MMDVM-Host -> DStarGateway on the Pi -> a reflector (REF, XRF,
/// DCS or XLX) and, optionally, ircDDB for callsign routing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DStarConfig {
    pub enabled: bool,
    /// The module letter MMDVM-Host answers on (A-Z).
    pub module: String,
    /// Reflector linked at start, like `REF001 C` or `XLX307 D`. Empty = none.
    pub reflector: String,
    pub self_only: bool,
    pub ircddb_enabled: bool,
    pub ircddb_host: String,
    /// Defaults to the callsign when empty.
    pub ircddb_username: String,
    /// Secret: left out of images built without secrets.
    pub ircddb_password: String,
}

impl Default for DStarConfig {
    fn default() -> Self {
        DStarConfig {
            enabled: false,
            module: "C".into(),
            reflector: String::new(),
            self_only: false,
            ircddb_enabled: false,
            ircddb_host: "ircv4.openquad.net".into(),
            ircddb_username: String::new(),
            ircddb_password: String::new(),
        }
    }
}

/// NXDN goes MMDVM-Host -> NXDNGateway on the Pi -> a reflector (the DMR
/// Master's NXDN system). The reflector is written into the gateway's hosts
/// file and its talkgroup set as the static talkgroup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NxdnConfig {
    pub enabled: bool,
    /// Radio Access Number, 0-63.
    pub ran: u8,
    pub talkgroup: u32,
    pub reflector_address: String,
    pub reflector_port: u16,
    pub self_only: bool,
}

impl Default for NxdnConfig {
    fn default() -> Self {
        NxdnConfig {
            enabled: false,
            ran: 1,
            talkgroup: 0,
            reflector_address: String::new(),
            reflector_port: 41400,
            self_only: false,
        }
    }
}
