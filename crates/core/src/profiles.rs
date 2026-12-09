//! Modem board profiles: how to put a board into its bootloader and flash it.
//!
//! The built-in list starts from the boards Pi-Star can flash. Methods are
//! taken from Pi-Star / MMDVM_HS install scripts as documented publicly and are
//! NOT verified on hardware yet; `verified` stays false until the spike
//! confirms each one. Custom profiles are stored by the server in the same shape.

use serde::{Deserialize, Serialize};

use crate::model::ModemConnection;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum FlashMethod {
    /// STM32 serial bootloader on the Pi's UART. The agent drives BOOT0 and
    /// RESET through the GPIO character device, then runs `stm32flash`.
    SerialGpio {
        boot0_gpio: u32,
        reset_gpio: u32,
        baud: u32,
    },
    /// STM32duino/Maple USB bootloader: `upload-reset` then `dfu-util`.
    Dfu { vid_pid: String, alt: u8 },
    /// Cannot be flashed automatically (needs jumpers, a vendor tool, etc.).
    Manual,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BoardProfile {
    pub id: String,
    pub name: String,
    pub connection: ModemConnection,
    #[serde(flatten)]
    pub method: FlashMethod,
    /// The Pi-Star command this replaces, for reference.
    pub pistar: String,
    pub notes: String,
    pub verified: bool,
    #[serde(default)]
    pub builtin: bool,
}

fn gpio(id: &str, name: &str, pistar: &str, notes: &str) -> BoardProfile {
    BoardProfile {
        id: id.into(),
        name: name.into(),
        connection: ModemConnection::Gpio,
        method: FlashMethod::SerialGpio {
            boot0_gpio: 20,
            reset_gpio: 21,
            baud: 57600,
        },
        pistar: pistar.into(),
        notes: notes.into(),
        verified: false,
        builtin: true,
    }
}

fn usb(id: &str, name: &str, pistar: &str, notes: &str) -> BoardProfile {
    BoardProfile {
        id: id.into(),
        name: name.into(),
        connection: ModemConnection::Usb,
        method: FlashMethod::Dfu {
            vid_pid: "1eaf:0003".into(),
            alt: 2,
        },
        pistar: pistar.into(),
        notes: notes.into(),
        verified: false,
        builtin: true,
    }
}

fn manual(id: &str, name: &str, conn: ModemConnection, pistar: &str, notes: &str) -> BoardProfile {
    BoardProfile {
        id: id.into(),
        name: name.into(),
        connection: conn,
        method: FlashMethod::Manual,
        pistar: pistar.into(),
        notes: notes.into(),
        verified: false,
        builtin: true,
    }
}

pub fn builtin() -> Vec<BoardProfile> {
    vec![
        gpio("mmdvm_hs_hat", "MMDVM_HS_Hat (14.7456 MHz)", "pistar-mmdvmhshatflash hs_hat", "Pick the clock that matches the TCXO on the board."),
        gpio("mmdvm_hs_hat_12mhz", "MMDVM_HS_Hat (12.288 MHz)", "pistar-mmdvmhshatflash hs_hat-12mhz", ""),
        gpio("mmdvm_hs_dual_hat", "MMDVM_HS_Dual_Hat (14.7456 MHz)", "pistar-mmdvmhshatflash hs_dual_hat", "Some clones need a BOOT0 jumper set or a pad closed before the bootloader answers."),
        gpio("mmdvm_hs_dual_hat_12mhz", "MMDVM_HS_Dual_Hat (12.288 MHz)", "pistar-mmdvmhshatflash hs_dual_hat-12mhz", "Some clones need a BOOT0 jumper set or a pad closed."),
        gpio("zumspot_rpi", "ZUMspot RPi (GPIO)", "pistar-zumspotflash rpi", ""),
        gpio("zumspot_rpi_duplex", "ZUMspot duplex (GPIO)", "pistar-zumspotflash rpi_duplex", ""),
        usb("zumspot_usb", "ZUMspot USB dongle", "pistar-zumspotflash usb", "Port is usually /dev/ttyACM0."),
        usb("zumspot_libre", "ZUMspot Libre / generic MMDVM_HS USB", "pistar-zumspotflash libre", ""),
        gpio("nano_hotspot", "Nano hotSPOT (GPIO)", "pistar-nanohsflash nano_hs", "Pins assumed to match MMDVM_HS hats; confirm before use."),
        manual("nanodv_npi", "NanoDV NPi", ModemConnection::Gpio, "pistar-nanodvflash pi", "Uses a vendor procedure; flash by hand for now."),
        manual("nanodv_usb", "NanoDV USB", ModemConnection::Usb, "pistar-nanodvflash usb", "Uses a vendor procedure; flash by hand for now."),
        manual("mdo", "MDO board", ModemConnection::Gpio, "pistar-mdoflash", "Procedure not researched yet."),
        gpio("stm32_dvm_pihat", "STM32-DVM PiHat (repeater class)", "manual stm32flash", "MMDVM (not MMDVM_HS) firmware, usually a .hex file. Pin numbers differ on some boards: check before flashing."),
        gpio("mmdvm_pi_repeater", "Generic MMDVM repeater board on GPIO", "manual stm32flash", "Set BOOT0/RESET pins to match the board."),
        manual("dvmega", "DVMEGA hat", ModemConnection::Gpio, "", "Not an STM32 bootloader flow; flash by hand."),
    ]
}

pub fn find<'a>(profiles: &'a [BoardProfile], id: &str) -> Option<&'a BoardProfile> {
    profiles.iter().find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_unique() {
        let p = builtin();
        let mut ids: Vec<_> = p.iter().map(|p| p.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), p.len());
    }

    #[test]
    fn round_trips_json() {
        for p in builtin() {
            let j = serde_json::to_string(&p).unwrap();
            let back: BoardProfile = serde_json::from_str(&j).unwrap();
            assert_eq!(back, p);
        }
    }
}
