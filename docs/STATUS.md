# Status (1.0.0, 2026-12-09)

## Tested on real hardware (Pi 3B+)

Network boot from the card's U-Boot (kernel and image over HTTP), boot from
SD slot A with the network up, DMR linking, card detection as `mmcblk2` with
the `mmc` overlay, and U-Boot reading the card's `dmrboot.env`. Newer
features (boot order pushed to the card, network watchdog, the server's
U-Boot fallback, the scan command) are covered by tests and emulation and
need a field check on each new image.


## Image builds from the admin UI

Tested with the real builder service and a stand-in build script: builder
online/offline, Check for updates against GitHub (kernel branches rpi-7.1.y
to rpi-7.4.y, program heads), build with a kernel branch resolved to its
commit, live log, success with the image installed and its kernel shown,
cancel (stops the build's process group), an unknown branch failing with a
clear message, duplicate versions and option-like input refused.

## Last heard, logs, SSH login and time (not yet in a built image)

Tested on x86 with real Mosquitto, Dropbear and OpenSSH, and RF events in
MMDVM-Host's JSON format (taken from its source at the pinned commit)
published to the broker:

- DMR and P25 RF calls reach the server with duration, BER and RSSI;
  lost and rejected calls are marked; network calls are ignored.
- Callsigns from an uploaded RadioID-format CSV. Last heard and live log
  pages update in place.
- Pi status page reads last heard from the server, and falls back to its own
  last 10 calls when the server is stopped.
- SSH: key and password logins work, a wrong password is refused, the host
  key fingerprint matches the one on the device page and survives an agent
  restart, and switching the device to "SSH off" stops Dropbear and removes
  the account.
- Not tested: a real modem producing the JSON, BusyBox `date` and `ntpd` on
  the Pi, Dropbear and the console login in the Buildroot image (needs the
  next image build).

## First real OS image (CI run 47650988615)

Built with the builder container on a GitHub runner in 2 h (no cache):
- Image set 34 MB: kernel8.img (Linux 6.12.61-v8), initramfs 22 MB
  compressed, root filesystem 34 MB unpacked, DTBs for Pi 3B+, 4 and 5,
  firmware for Pi 3B+ and 4, 360 overlays.
- Root filesystem contains MMDVM-Host, DMRGateway, P25Gateway,
  dmrboot-agent, mosquitto, stm32flash, dfu-util, iproute2, busybox ntpd and
  the init scripts; every shared library the programs need is present.
- The image's ARM programs, run under emulation against a local boot server:
  the agent enrolled and applied its config, all three programs connected to
  the image's MQTT broker, DMRGateway logged in to a stand-in master and
  P25Gateway linked to a stand-in reflector.
- Uploaded to the boot server: served over TFTP byte for byte, and the
  universal SD image (38 MB) passes fsck with the same initramfs.

## Tested

On an x86 Linux development machine, with no Raspberry Pi or modem attached:

- 56 unit tests (config generation, validation, fingerprints, TFTP option
  parsing, path traversal, database, form parsing, passwords, MBR layout).
- `cargo clippy --all-targets` and `cargo fmt --check` clean.
- Server: login, cross-site POST refused, boot image upload, TFTP transfers
  of 2.2 MB (blksize option) and 52 KB (512-byte blocks) byte-identical,
  traversal refused, generated `config.txt` per serial.
- Keyless enrollment: the agent shows up pending with the same fingerprint
  in the admin UI and on its status page. Approval is refused without the
  fingerprint box or with a hostname as the master address.
- Approval reaches the agent in one poll. Config files are written to RAM
  with mode 0600 and the programs start. A config change (P25 off)
  reaches the agent on its next heartbeat and restarts only the programs.
- Commands: detect modem and restart round trip. Maintenance page:
  one-time password, wrong password refused, flash attempt fails cleanly
  without GPIO and restarts the modes.
- SD images (universal and per-device): MBR + FAT32 pass `fsck.fat`, the
  files match the image set, `device.json` leaves the password out by default.
- Offline: with the server stopped, the agent cold-starts from the SD
  card's `device.json`. It switches to the server's config with the password
  when the server comes back, with no reboot.
- SD card provisioning (agent writing to a card image file, real server):
  a blank card written on "Write SD card now" and verified; a settings
  change rewrote the DMRBOOT card on its own after the settle time; a FAT
  card with a file was left byte-identical and the forced write refused;
  "never" mode refused; a request for an image the server no longer has is
  refused. Card detection checked against cards made by `mkfs.vfat` and
  `mkfs.exfat` (empty, with OS housekeeping folders, with files).
- Two image slots (same setup, Pi 4 model): blank card written in the slot
  layout; a network-booted Pi on a newer image filled slot B and made it
  main with slot A kept; a Pi booted from slot B tried the pinned image
  from slot A (trial recorded, `tryslot.txt` pointing at A); coming back up
  on slot B rolled the trial back and marked the image; Update SD card now
  tried it again and booting slot A healthy for the settle time kept it.
  The TFTP server answers `tryboot.txt` with the normal config.
- **Real upstream programs** (built from the pinned commits, run by the
  agent with generated configs):
  - DMRGateway starts and sends a login (`RPTL`, ID 9999001) to a stand-in master.
  - P25Gateway loads the JSON hosts file, links statically to TG 10100
    and polls a stand-in reflector with the callsign.
  - MMDVM-Host parses its config and stops at "Cannot open device"
    (no modem), and the agent restarts it with backoff.
- Agent cross-compiles to a 2.5 MB static aarch64 binary.

## Not tested yet (needs hardware or a full build)

- Network boot on a real Pi 3B+, Pi 4 and Pi 5. Not yet confirmed: RouterOS
  DHCP options, TFTP speed over the tunnel, the bootloader accepting the
  1408-byte block size, network-to-SD fallback timing, and Pi 5 booting the
  bcm2711 `kernel8.img`.
- RAM headroom on 1 GB boards (34 MB root filesystem, expected fine).
- Modem flashing on real boards: GPIO BOOT0/RESET (20/21) per board,
  `stm32flash` options, and USB DFU (`upload-reset` is not in the image yet).
- DMR and P25 against your actual DMR Master: master port and password
  handling, and the P25 reflector port and talkgroup.
- The firmware side of the slots on real hardware: `os_prefix` with
  `include` from `config.txt`/`tryboot.txt`, and `reboot "0 tryboot"` (via
  the reboot system call) on Pi 4 and Pi 5. Not tested on a Pi 3B+ either.
- SD card writing on a real Pi: card hot-plug detection, `/dev/mmcblk0`
  write speed, unmounting `/boot` when booted from the card, and BusyBox
  `blockdev` (added to the image; needs a new build).
- HTTP boot on Pi 4/5 (needs signed boot images; not used yet).
- MMDVM-Display, the I2C and UDP modem protocols, the spare-slot mirror and
  "write to slot A/B": built and unit-tested, not run on real hardware. A new
  boot image build is needed for MMDVM-Display and the Dropbear fix.

## Suggested next step: hardware spike

1. Build the image set (`os/build.sh`) and upload it.
2. One Pi 4 with an MMDVM_HS hat and one Pi 3B+: network boot through a site
   router, then the universal SD card. Time both.
3. Approve, check DMR and P25 against the master, pull the network,
   power-cycle with the server down.
4. Flash one GPIO hat and one USB modem from the admin UI.
