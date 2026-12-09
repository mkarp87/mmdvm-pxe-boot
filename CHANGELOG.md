# Changelog

## 1.0.0

First production release.

- Boot server, builder and RAM-only endpoint OS for Raspberry Pi 3B+, 4 and 5.
- SD cards written by the Pis themselves, with two image slots, SHA-256
  checks and automatic rollback.
- Configurable boot order (network, slot 1, slot 2): one site-wide default and
  a per-device override, pushed to the card by the agent.
- U-Boot on the Pi 3B+ card: waits for the SD controller, retries reading the
  card, then falls back to the network. The card is found as `mmcblk0` to
  `mmcblk2` (the `mmc` overlay moves it to `mmcblk2`).
- Local Pi page: scan for an SD card, update the card now, rebuild the whole
  card.
- Network watchdog on the Pi: writes `dmrboot-log.txt` to the card and reboots
  when no wired interface appears; the server steers a Pi away from U-Boot
  network boot if it never checks in after a handover.
- MMDVM-Display used directly for Nextion screens (MMDVMHost `[Nextion]` with
  `Port=modem`); NextionDriver removed.
- Analog repeater endpoint image, built from a source zip kept outside this
  repository.
- Image types: MMDVM, ADS-B, FlightAware, analog endpoint.
- Licensed under GPL-3.0.
