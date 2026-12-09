# EEPROM management - source test release

This release adds administrator-controlled recovery-card generation and read-only EEPROM reporting for Raspberry Pi 4 and Pi 5. Pi 3 B+ native network boot and existing OS/SD recovery behavior are unchanged. No device is remotely flashed, rebooted, or reconfigured automatically by this feature.

## Server setup

The recovery-card generator uses the official Raspberry Pi `rpi-eeprom-config` Python utility, not a replacement implementation. On the server, obtain a trusted official release of https://github.com/raspberrypi/rpi-eeprom and place its checkout at `/opt/rpi-eeprom` (review and pin the release you intend to use). For example, if that directory does not already exist:

```sh
sudo git clone https://github.com/raspberrypi/rpi-eeprom.git /opt/rpi-eeprom
```

Add the following mount to the **existing** Compose override under the `dmrboot` service, merging rather than replacing other settings:

```yaml
services:
  dmrboot:
    volumes:
      - /opt/rpi-eeprom:/opt/rpi-eeprom:ro
```

Alternatively uncomment the optional mount in the main Compose file. The updated server image includes Python 3 and the recovery helper. Preserve your local TFTP/public URL, data directory, and builder cache. Validate the merged configuration and rebuild the server. Do not delete volumes or clean the repository's untracked data.

## Generate a utility card

1. On the Enrollment page open **EEPROM recovery utility**, also available from the device EEPROM panel (`/eeprom`).
2. Use Raspberry Pi Imager to prepare the official network boot utility for the exact target Pi model. Copy its original `recovery.bin`, `pieeprom.bin` (or `.upd`), and `pieeprom.sig` files from that card. Use matching files from a trusted official release. The generator does not download firmware automatically.
3. Select Pi 4 or Pi 5, upload the three files, select the profile and explicitly confirm compatibility. Default profile: `BOOT_ORDER=0xf21`, `TFTP_FILE_TIMEOUT=120000` milliseconds, `NET_BOOT_MAX_RETRIES=2`. Other supported boot orders are network-first `0xf12` and SD/USB/network `0xf241`.
4. Download the resulting compressed FAT32 SD image and write it to a **spare utility card** with Raspberry Pi Imager's custom-image option (this erases that spare card). This is not the normal DMRBOOT device OS image.
5. On a device with the new agent and a readable EEPROM baseline, optionally track the expected profile before applying the update. Use reliable power; power off, insert the utility card, power on, and wait for the documented recovery success indication. Power off, remove the utility card, and boot normally. Do not reuse across different models. Follow the official recovery instructions if flashing fails.

The generated card includes `BOOTCONF.TXT` and `ORIGCONF.TXT` for review. The original config is from the supplied firmware image, **not** a backup of the running device's EEPROM. Export the actual device's existing configuration separately if needed before flashing. The helper checks the input image size, original SHA-256 signature, supported profile, and readback of the changed image; it preserves unrelated settings from the supplied image. A checksum does not authenticate the source. The recovery executable itself cannot be independently verified as matching the selected model; the operator must verify provenance and compatibility. Secure-boot/signed or ambiguous conditional configurations are unsupported. Do not use on those devices.

## Device readback

Rebuild the builder image and then the OS image for the updated agent and kernel NVMEM support. The server alone can generate cards, but the old agent cannot report the new EEPROM fields. Existing heartbeat messages without EEPROM data remain supported. On supported hardware the agent reads the firmware-cached bootloader configuration through the device tree/NVMEM interface or available `vcgencmd`; no SPI flash writes are performed. Missing readback is shown as unknown. Firmware build date is displayed in browser-local time when available. A pending verification is completed once on a subsequent boot reporting all three values; a mismatch is audited and optionally sent via the existing Telegram integration. There is no routine boot notification. A device that never reconnects cannot confirm its update.

## Validation and limitations

- Six Python tests use synthetic firmware and a mock of the official tool. They exercise checksums, configuration preservation, model sizes, profile rejection and failed readback.
- Builder shell syntax and YAML parsing checked. Rust formatting, Clippy, compilation, and tests have not been run in this environment. Run the repository CI before deploying.
- Actual Raspberry Pi firmware processing, FAT recovery image booting, NVMEM readback and flashing have not been tested on hardware. Test a spare local Pi with reliable power and an official fallback recovery card first.
- Remote update (staging): on a device's EEPROM panel, "Update over the network" takes the same three official files as the card generator, builds the update, and sends the Pi a command that puts `recovery.bin`, `pieeprom.upd` and `pieeprom.sig` on its DMRBOOT SD card (image and signature first, `recovery.bin` last, each read back). Nothing is flashed by that command. After the Pi reports success, press Reboot Pi; the bootloader finds `recovery.bin` on the card, applies the update and restarts. The device's tracking then verifies the settings on the next boot. It needs a managed SD card in the Pi (a network-only Pi cannot use it; no documented network way to run `recovery.bin` was found), a readable EEPROM baseline, and a Pi 4 or 5. Not tested on hardware: try a spare Pi with reliable power first.
- There is no automatic flashing and no direct SPI write from the running OS.
- This does not resolve all possible causes of early TFTP termination. The longer timeout is a diagnostic configuration; verify actual results on the target Pi 4.

Official references: https://www.raspberrypi.com/documentation/computers/raspberry-pi.html and https://github.com/raspberrypi/rpi-eeprom .
