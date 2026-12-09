# Automatic modem UART test release

Based on the complete resilient source ZIP. New devices default to serial port `auto`; existing explicit ports are preserved. Upgrade server AND agent image before selecting `auto`. GPIO connection mode checks the GPIO PL011 (RP1 UART0 on Pi 5) then USB ttyUSB/ttyACM; USB mode checks only USB. Explicit ports skip detection. The probe sends only MMDVM GET_VERSION at the configured baud, before the host starts, and excludes a configured separate serial display. Do not use auto USB probing on a device with unrelated serial equipment that cannot safely receive bytes. Maximum eight candidates, three seconds each, retry after 30 seconds. A successful response creates /dev/mmdvm-uart. The dashboard displays the resolved path or diagnostic and existing host logs supply the firmware description. No new Telegram modem alerts. Remote firmware flashing requires an explicit verified path.

Automatic GPIO mode makes disable-bt the effective Pi 3/4 overlay if None was selected; manually selected explicit paths retain their overlay settings. SD settings revisions are synchronized ahead of image updates, without requiring linked radio modes, subject to existing managed-card, insertion, policy and server-configuration checks. Changed files are read back. This does not automatically rewrite a card with the same saved revision or an unknown/corrupt boot filesystem. Save a new device revision and use Update SD card now; verify completion, then reboot manually. No automatic corrective reboot is introduced because the persistent reboot guard and power-loss behavior require hardware validation. Existing trial/recovery reboots are unchanged.

## Test checklist
- Build server and agent with cargo test --workspace, then rebuild OS image. Test one node first.
- On Pi 3 B+ and Pi 4 check disable-bt, GPIO aliases and /dev/mmdvm-uart; Pi 5 check RP1 UART0 (not debug UART).
- Test USB modem, a separate Nextion serial port, manual override, missing modem, late USB enumeration and server outage.
- Verify a changed config revision can update a managed SD card with MMDVM down, then manually reboot and verify the UART.
- Validate legacy agents before enabling auto on those devices.

Rust and hardware tests not executed here: compiler, Docker and Pi hardware unavailable. Added source-level regression tests are unrun. Archive inventory and CRC checked separately. This is a source test release, not a production-validated image.
