# MMDVM PXE Boot

[![CI](https://github.com/mkarp87/mmdvm-pxe-boot/actions/workflows/ci.yml/badge.svg)](https://github.com/mkarp87/mmdvm-pxe-boot/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)
![Version 1.0.0](https://img.shields.io/badge/version-1.0.0-green.svg)

Network boot and management for RAM-only Raspberry Pi MMDVM endpoints
(DMR and P25 repeaters and hotspots), as a companion to the DMR Master System.

- **Boot server** (one container): admin web UI, TFTP and HTTP boot files,
  keyless enrollment, per-device settings, SD image builder, modem firmware
  flashing, audit log. SQLite storage.
- **Builder** (second container, optional): builds the Pi OS when you click
  **Start build** in the admin UI, with a choice of kernel and program
  versions, and installs the result into the boot server.
- **Endpoint OS**: one small image for Pi 3B+, Pi 4 and Pi 5 that runs
  entirely from RAM. MMDVM-Host, DMRGateway, P25Gateway, DStarGateway and NXDNGateway are supervised by
  `dmrboot-agent`. Nothing is written to disk, and the same files boot from
  the network or from an SD card.

All example values in this repository are made up (documentation address
ranges such as 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24; callsign N0CALL).

![Devices](docs/screenshots/devices.png)

## How it works

```
 Pi --DHCP--> site router (next-server = boot server)
  |
  +-- network boot: TFTP over WireGuard --> boot server  (admin UI :8082)
  +-- or SD card: same kernel + initramfs, mounted read-only
  |
  +-- dmrboot-agent: hello (serial + MAC) -> pending -> approved -> config
  +-- MMDVM-Host <-> DMRGateway --> DMR master (UDP 62031)
  +-- MMDVM-Host <-> P25Gateway --> master's P25 reflector (UDP 41000)
```

1. A new Pi boots from the network or the **universal SD image** and reports
   its serial number and MAC. It shows up in the admin UI as **pending**, with
   a short **fingerprint code** that the Pi also shows on its status page.
2. You match the fingerprint, then set the hostname, static address, modem,
   modes (DMR and P25 each switch on or off) and station settings, and
   approve it.
3. A pending Pi checks in once an hour (set under **Enrollment → Pending
   check-in**, 1–1440 minutes), so it picks up its settings at its next
   check-in, or straight away if you power-cycle it after approving. It writes
   `MMDVM-Host.ini`, `DMRGateway.ini` and `P25Gateway.ini` into RAM and
   starts the enabled programs.
4. Later edits reach the Pi on its next heartbeat and restart only the
   programs, not the Pi.

### Surviving network loss

- **While running:** everything is already in RAM. The Pi never reboots
  because the boot server or the master is unreachable. DMRGateway is
  restarted if the master login stays down (5 min, doubling to 30 min). A
  hardware watchdog reboots only on a full system hang.
- **Cold boot with the server down:** Pi 4/5 try the network first, then the
  SD card. A **per-device SD image** carries that Pi's settings, so it comes
  up without the server. The master password is left off the card unless you
  switch that on for the device; without it, DMR logs in once the server
  answers again. A Pi 3B+ boots from the SD card first whenever one is in it;
  with an image that holds U-Boot, its card tries the network first and boots
  its own slot only when the server cannot be reached (see "U-Boot on the SD
  card").

## Running the boot server

```sh
mkdir data && sudo chown 10001 data
docker compose up -d
```

Edit `DMRBOOT_PUBLIC_URL` in `docker-compose.yml` first: it's the address
every site uses to reach this server (for example the headend's tunnel
address). It goes into each Pi's boot command line and onto SD cards. You
can also set it later under **Site settings**.

On first start the server creates an `admin` account. Set
`DMRBOOT_ADMIN_PASSWORD`, or read the generated password from
`data/initial-admin-password.txt` and then delete that file.

| Variable | Default | Meaning |
| --- | --- | --- |
| `DMRBOOT_DATA` | `/data` | Database, image sets, firmware files |
| `DMRBOOT_HTTP` | `0.0.0.0:8082` | Admin UI, agent API, `/boot/` files |
| `DMRBOOT_TFTP` | `0.0.0.0:69` | TFTP for network boot (`off` to disable) |
| `DMRBOOT_PUBLIC_URL` | (none) | URL the Pis use; overridden by Site settings |
| `DMRBOOT_ADMIN_USER` / `DMRBOOT_ADMIN_PASSWORD` | `admin` / random | First account only |
| `DMRBOOT_TRUST_PROXY` | `0` | Honour `X-Forwarded-For` (behind nginx) |
| `DMRBOOT_COOKIE_SECURE` | `0` | Mark the session cookie Secure (HTTPS) |

The container uses host networking because TFTP replies come from ephemeral
UDP ports. Port 8082 is used because 8080 and 8081 belong to the DMR Master
and DMR Network Server.

Set `DMRBOOT_TFTP` to the address the Pis are told (DHCP option 66 /
next-server), for example `10.255.0.254:69`. With `0.0.0.0` the kernel may
answer from another address and the Pi drops the reply. A Pi 3B+ fetches TFTP
in lock-step 512-byte blocks (about 17 KB/s at 30 ms round trip), so a full
network boot over a WAN takes about an hour: keep the boot server on the
Pi's LAN, or use the SD card.

**Modem and screen.** The device page has the extra MMDVM-Host modem
settings (protocol, per-mode TX levels, COS lockout, trace, debug) and a
Screen section: Nextion, TFT Surenoo, LCDproc or framebuffer, run by
MMDVM-Display. HD44780 and OLED need extra libraries and are not in the image.

**Light network boot.** Images built from this version contain `stage1.cpio.gz`,
a small first stage. A network-booting Pi (with the public URL set) gets the
kernel and this stage over TFTP, which downloads the full OS over HTTP, checks
its SHA-256 and switches into it. This cuts the lock-step TFTP transfer a
Pi 3B+ does over a WAN from the whole image to roughly the kernel plus a couple
of MB. Images without stage 1 still boot the old way; turn the option off on
the Enrollment page to force that. Untested on real hardware.

**Heartbeat.** Enrollment, "Heartbeat (seconds)" (5-300, default 20) sets how
often running Pis check in. A longer interval means less traffic but later
commands and settings; a Pi shows offline after four missed heartbeats.

**Modem firmware.** The Modem firmware page can download the newest MMDVM_HS
release (hotspot boards: ZUMspot, MMDVM_HS hats, Nano, Skybridge) from GitHub
and check weekly for a new one. Other boards (repeater STM32 boards) still need
their file uploaded by hand.

**SD card slots.** By default a Pi that is up to date copies its running image
into the spare slot as a backup (Settings, "Keep a copy..."). A device page can
also write the running image to slot A or B and make it the main one; the slot
the Pi booted from is never overwritten.

## Site and Pi setup

**Router DHCP (each site):** set next-server (option 66) to the boot
server, and option 43 to `Raspberry Pi Boot`. Keep static Pi addresses
outside the DHCP pool. The Enrollment page shows these values for your server.

**Pi 4 / Pi 5, once per board** (boot Raspberry Pi OS from any SD card):

```sh
sudo rpi-eeprom-config --edit
# BOOT_ORDER=0xf12    network first, then SD card
```

**Pi 3B+:** network boot is enabled from the factory, but the boot order is
fixed in the chip: an SD card always comes first, and there is no EEPROM to
change. To make a 3B+ always boot from the network, give it a
**network-boot card**: a FAT32 card holding only `bootcode.bin`. The Pi loads
`bootcode.bin` from the card, which then boots over the network. It is also
newer than the network boot code built into the chip, so boots are more reliable.

- **No settings file is needed.** Don't add `config.txt` or `start.elf`.
  With `start.elf` on the card, the Pi boots from the card instead.
- Easiest: **Enrollment & SD images → Download Pi 3B+ network-boot card**.
  It's built from the active image's `bootcode.bin` and has the label
  `DMRNETBOOT`, so SD card updates never touch it.
- By hand: see [`os/pi3-netboot-card/`](os/pi3-netboot-card/README.md).
- Leave the card in the Pi. Trade-off: with this card the Pi can't start
  while the boot server is unreachable. For a site that must come up on
  its own, use the device's own SD card instead.

## Building the endpoint OS

Builds run from the admin UI. `docker compose up -d` starts the **builder**
service next to the boot server. It shares the `./data` folder and keeps its
downloads and build output in the `builder-cache` volume (allow about 25 GB).

1. Open **Boot images**. "Builder online" should show.
2. Optionally click **Check for updates**. This lists the newest Raspberry Pi
   kernel branches and the newest MMDVM-Host, DMRGateway and P25Gateway
   commits, next to what the active image runs.
3. Enter a version, choose a kernel (the default, a newer branch from the
   list, or any commit, branch or tag) and click **Start build**. The program
   versions are under the same form.
4. Watch the log. The first build takes an hour or more. Later builds reuse the
   cache, and changing the kernel rebuilds only the kernel.
5. The finished image appears under **Installed images**. Pin one test Pi to
   it on its device page, reboot it, check it, then **Make active**.

Each image records the kernel and program commits it was built with
(`manifest.json`), so you can see on the Boot images page what every image
runs.

Without the UI (for example on a build machine):

```sh
os/build.sh 1.0.0                                   # -> os/output/dmrboot-1.0.0.tar.gz
DMRBOOT_KERNEL_COMMIT=<commit> os/build.sh 0.1.1    # another kernel
```

Then upload the `.tar.gz` on **Boot images**. CI also builds image sets
on `v*` tags, or when you run the workflow with "build the OS image" ticked.

The builder runs Buildroot 2026.02.3 with the tree in `os/external`. Default
pinned commits (GPL-2.0 programs by G4KLX):

| Part | Default commit |
| --- | --- |
| Kernel (raspberrypi/linux, rpi-7.4.y) | `b2107029bc650f318fcb7e94c397f0f950c5a8a7` |
| MMDVMHost (`MMDVM-Host`) | `456ecdfb31505d0f3db4e8738cd3f8287f8809a0` |
| DMRGateway | `d75d466c4bb4168a67ea6b36b006a05865b87f97` |
| P25Clients (`P25Gateway`) | `9893f49d3597863e6143216bb573e9f773e051f7` |
| MMDVM-Display | `478ba9110fbdf4b8dd2598de4b4a0b5c6e61e9f2` |

The config generators in `crates/core/src/ini.rs` follow these program
versions. A newer program commit can rename settings, so try it on one Pi
first. If you give the image to others, you must also offer the matching
source; Buildroot collects it with `make legal-info`.

## Last heard, logs and logins

**Last heard (RF).** MMDVM-Host publishes each transmission as JSON on the
Pi's local MQTT broker. The agent reads it and sends each RF call to the
boot server: start, then end with duration, BER and RSSI (as an S-meter,
S9 = -93 dBm). Calls that arrive over the network are not recorded. The
**Last heard** page shows every Pi's calls, refreshing every 5 seconds, and
each device page shows its own.

![Last heard](docs/screenshots/last-heard.png)

**The Pi's status page** (port 80) asks the boot server for that Pi's last
heard list when you open it, with a 2-second limit. If the server can't
answer, it shows the Pi's own last 10 calls instead (IDs only). The Pi keeps
almost nothing in RAM for this: the last 10 calls and 200 log lines, plus an
upload queue capped at 1,000 log lines and 200 calls that only fills while
the server is unreachable (oldest dropped first).

![Pi status page](docs/screenshots/pi-status-page.png)

**Callsigns** come from the RadioID user list (`user.csv`), downloaded with
**Update now** and then weekly, or uploaded by hand under Site settings.

**Logs.** Every line from MMDVM-Host, DMRGateway, P25Gateway, Dropbear and
the agent streams to the server: **Open live log** on the device page.
Last heard and logs are kept 30 days by default (**Site settings → Time and
history**).

**Login (SSH and console).** Set one login for all Pis under **Site
settings → Pi login**: username, password (stored and sent only as a
SHA-512 crypt hash) and SSH public keys. Each device can use the site login,
its own login, or switch SSH off. It is off until you enable it. The agent
creates the account (full admin rights, uid 0) and runs Dropbear on port
22. Each Pi's host key is kept on the server, so it stays the same across
reboots; the device page shows its fingerprint and a `known_hosts` line.
The login also works on the HDMI console. A per-device SD card carries the
login, so SSH works when the Pi starts offline from its card.

**Time.** The Pi has no clock battery. On first contact the agent sets the
clock from the boot server if it is unset, then runs ntpd with the device's
NTP field or the site list (**Site settings → Time and history**; default
`gateway pool.ntp.org`). The status pages show whether the clock is synced.

## SD cards written by the Pis

A Pi can write its own SD card, so every Pi keeps an up-to-date offline
fallback without anyone burning cards by hand. Put a blank card in a running
Pi, or leave its DMRBOOT card in, and the Pi takes care of it. Rules are on
**Enrollment → SD cards written by the Pis**; each device can be set to
"Never write this Pi's card" on its page.

What the agent will write:

| Card in the slot | What happens |
|---|---|
| Blank: no partitions, or one empty FAT32/exFAT partition as cards come from the shop | Installs this Pi's card (if "install onto a blank card" is on) |
| DMRBOOT card (written by this system) that is older than what the Pi runs, or from another Pi, or the universal card | Rewrites it (if "update a DMRBOOT card" is on) |
| Anything else: files on it, Pi-Star or Raspberry Pi OS, two partitions, GPT, the Pi 3B+ network-boot card | Never touched |

Folders an OS adds on its own when a card is plugged in (`System Volume
Information`, `.Spotlight-V100`, `.fseventsd` and other names starting with
a dot) do not count as files.

Safety rules:

- The card always gets the **image the Pi is running**, not the newest one
  on the server, and only settings from the server, never from the old card.
- An automatic write waits until the card has been in the slot for a minute
  and the Pi has run its current image and settings with **every enabled mode
  linked** for the settle time (default 30 minutes). A bad image or a broken
  config never replaces a good card.
- Sector 0 is cleared first and written last. A write that is cut off by a
  power loss leaves a card that reads as blank and is written again, never a
  half card that looks valid.
- The download is checked against the server's SHA-256, then the whole card
  is read back from the card (not the page cache) and checked again. A card
  that does not read back what was written (worn or fake) shows **Write
  failed**; the Pi tries again after an hour.
- When the Pi booted from that card, its boot partition is unmounted for the
  write and mounted again afterwards. The OS runs from RAM, so nothing
  running is affected.

### Two image slots

Every DMRBOOT card holds two complete images, so an upgrade never replaces
the last image that worked:

```text
config.txt / tryboot.txt   end with "include slot.txt" / "include tryslot.txt"
slot.txt                   os_prefix=slot-a/   <- the slot that boots normally
tryslot.txt                os_prefix=slot-b/   <- the spare slot
slot-a/  slot-b/           kernel, initramfs, device trees, overlays, cmdline.txt
bootcode.bin start*.elf fixup*.dat card.json device.json enroll.json
```

The firmware's `os_prefix` setting picks the slot. `slot.txt` is a
fixed-size file smaller than one sector, so switching slots is a single
sector write.

- **Pi booted from the network:** it runs the server's image, so once it
  has been healthy for the settle time it writes that image into the spare
  slot and makes it main. The previous image stays in the other slot.
- **Pi 4 or Pi 5 booted from its card:** when the server has a different
  image for it (its pin, or the active image), it writes that image into
  the spare slot and restarts with a one-shot firmware *trial boot* (only
  when no call is on the air). It keeps the new image once every mode has
  been linked for the settle time. If the new image doesn't get there
  within 15 minutes after that, the agent restarts it into the old slot.
  If it hangs, crashes or loses power, the watchdog or the next power-on
  boots the old slot anyway, because the trial flag only lasts one boot.
  A rolled-back image is listed on the device page and not tried again
  automatically.
- **Pi 3B+ booted from its card:** the firmware has no trial boot, so it
  only tries a new image when you press **Update SD card now**. If the image
  starts but doesn't prove itself, the agent switches back. If it hangs
  while booting, power-cycling won't bring it back; pull the card and
  re-burn it, or network-boot the Pi.
- A Pi 4/5 that boots from the network first comes back on network boot
  after a trial restart. The trial is then cleared without blaming the
  image, and the card is brought up to date the network-boot way.

**Update SD card now** skips the waits, and retries an image that was
rolled back. **Rewrite whole card** writes everything again: slot A gets the
running image, slot B is emptied and the boot firmware files are refreshed.
The firmware files are otherwise left as they are, so a slot update never
pairs an untested firmware with the image it falls back to. Cards written
before this change, which have a single image, are rewritten once into the
new layout. A card needs about 512 MB for its boot partition.

The device list has an **SD card** column (Current, Older, Blank, Writing,
Trying new image, Write failed, Old layout). The audit log records every
write, trial, rollback and change of the main image. Each card's
`card.json` records which Pi it belongs to, the image in each slot, any
trial in progress and the images that were rolled back. To see what the agent makes of a card:

```sh
dmrboot-agent probe-sd            # /dev/mmcblk0
dmrboot-agent probe-sd card.img   # any device or image file
```

## Image types and device roles

When starting a build, pick the **Image type**; the image holds only that
type's programs (plus the agent):

- **MMDVM hotspot or repeater**: MMDVM-Host, DMRGateway, P25Gateway,
  MMDVM-Display, mosquitto, flashing tools.
- **ADS-B receiver**: readsb with an RTL-SDR, feeding the aggregators you
  pick (adsb.lol, adsb.fi, airplanes.live), with the tar1090 map.
- **FlightAware PiAware**: dump1090-fa, PiAware and the MLAT client, with
  the SkyAware map. Leave the feeder ID empty: PiAware gets one at first
  login, the Pi reports it and the server keeps it. Then claim it at
  flightaware.com/adsb/piaware/claim.
- **Analog repeater endpoint**: analog-system-endpoint with the
  `endpoint.toml` from the device page. The program's source is not in this
  repository: put a zip of it in the builder's `endpoint` folder
  (`./endpoint` next to `docker-compose.yml`, or `/opt/builder/endpoint` on a
  remote builder) and the builder compiles it into the image. The newest
  `*.zip` there is used. Alternatively save a GitHub token (read-only access to
  that repo) under **Site settings, Analog endpoint source**; builders then
  clone it. A zip, when present, is used first.

- **MeshCore message display**: shows a
  [RemoteTerm](https://github.com/mkarp87/Remote-Terminal-for-MeshCore) server's
  messages full screen on HDMI. See below.

Each device's **Role** (device page) picks what it runs. Every type has its
own active image ("Make active" on Boot images sets it for that image's
type); an unpinned device boots the active image for its role. The device
page warns when its image cannot run its role.

ADS-B and FlightAware serve their map on port 8080 of the Pi (link on the
device page); map data and up to an hour of trails live in RAM. Switching
the image type between builds rebuilds only the root filesystem from cached
packages.

### MeshCore message display

A read-only screen with the latest messages, who sent them, channel activity
over 15 minutes and recently heard names. No keyboard or mouse is needed. It
asks RemoteTerm's `/api/display/feed` every few seconds and never talks to the
radio, so RemoteTerm needs that endpoint (the `display-feed` branch).

1. On **Boot images**, build an image of type *MeshCore message display*.
2. Approve the Pi with that role and fill in the RemoteTerm address, its login
   if it has one, and the certificate fingerprint.

A certificate made on the RemoteTerm machine is not publicly trusted. When you
save the device page, the boot server connects to RemoteTerm, reads that
certificate and tells the Pi to accept exactly that one. The first certificate
seen is trusted, so save while the network is one you trust. After renewing the
certificate, empty the fingerprint field and save again.

| Pi | Boots from | Network |
|----|------------|---------|
| Zero 2 W | SD card (it cannot network boot) | Wi-Fi |
| 3B+, 4 | network or SD card | cable; Wi-Fi with an SD card |

For Wi-Fi, download the **MeshCore display card** on the Enrollment page, write
it, and edit `meshcore.conf` on the card's first partition: `WIFI_SSID`,
`WIFI_PSK`, `WIFI_COUNTRY` (and, if you like, the `REMOTETERM_*` lines).
Settings saved on the device page win over the `REMOTETERM_*` lines. Wi-Fi is
read only from the card, so build the card again after changing it in the admin
UI. Wi-Fi networks need WPA2 with a password; static addresses apply to cabled
Pis only. The Wi-Fi password is stored on the card in plain text.

The image build and the Wi-Fi start-up have not yet been run on real hardware.

## Unifi Camera Viewer

The Unifi Camera Viewer role shows RTSP cameras on the Pi's HDMI screen using
[viewpie](https://github.com/snoack/viewpie). Build an image of type
**Unifi Camera Viewer**, make it active, then choose that role for the Pi.

- **Load from UniFi:** enter the console address and an API key under Site
  settings, then press **Load cameras from UniFi** on the device page. It
  switches on a camera's RTSPS stream if needed. Not yet tried against a real
  console.
- **Camera page on the Pi:** set a password for it on the device page. After
  that, `http://<the Pi>/cameras` loads cameras from the UniFi console on the
  Pi's own network and lets you pick them. The choice is saved on the SD card
  and replaces the list from the boot server, also after a card update. To set
  a Pi up for another site: set the role and password, write its SD card,
  move it, and open the page there. Use DHCP rather than a fixed address. The page is plain HTTP, so use it on a network you trust.
- **Cameras:** one per line, `name address [fullscreen address]`.
- **Layout:** leave empty for an even grid, or draw one (`a a b / a a c / d e .`)
  and give each slot a tile line such as `e: garage, street @20`.
- **Second screen:** add tiles for it and name both connectors.
- **Advanced:** a complete `viewpie.yaml` can replace all of the above.

The image build downloads viewpie's release and the Debian and Raspberry Pi
video libraries it needs (about 125 MB unpacked), for hardware decoding.
A Pi 3B+, 4 or 5 is recommended. Camera addresses count as passwords: a
device's SD card only holds them when the device page says passwords may, so
without that a card booted while the boot server is down shows no cameras.

Not yet tried on a Pi.

## Device groups

Groups page: add groups (none exist by default), e.g. pilot, MMDVM, NanoPi,
FlightAware. Each group can set a boot image for its members; a device's own
pin on its page overrides the group, and a group without an image leaves
each member on the active image for its role. Members are picked on the
group or on the device page.

So the image a device boots is: its own pin, else its group's image, else the
active image for its role.

## U-Boot network boot (Pi 3B+ and Pi 4)

The Pi 3B+ firmware fetches files over TFTP in 512-byte lock-step blocks,
which over a WAN takes tens of minutes for the kernel alone. With "U-Boot
network boot" on (Enrollment page, on by default) and an image built with
U-Boot, the firmware loads only `u-boot.bin` (about 700 KB) over TFTP. U-Boot
then fetches `<serial>/uboot.txt` over TFTP (or `uboot.txt` when it cannot read
the serial: the Pi then boots the active image and sorts itself out after
boot), and downloads the kernel and the full image over HTTP. Needs an
`http://` public URL; an https URL or a name that does not resolve leaves the
normal boot in place. The Pi 5 keeps the firmware boot (light boot). Turning
the setting off returns the Pi 3B+ and Pi 4 to the firmware boot.

### U-Boot on the SD card (Pi 3B+): configurable boot order

A Pi 3B+ always boots from a card in its slot, so U-Boot on the card is what
decides between the network and the card. With an image that holds
`u-boot.bin` (and U-Boot network boot on), the card the Pis write for
themselves starts U-Boot from the card:

1. The firmware and `u-boot.bin` come off the card (SD moved to the Arasan
   controller with `dtoverlay=mmc`, which is more reliable than the default
   one), so only the kernel and image cross the network, over HTTP.
2. U-Boot waits for the card, reads `dmrboot.env` (retrying a few times) and
   tries the boot methods in your order. If no card can be read at all it
   goes straight to the network.
3. Before booting a slot, U-Boot checks the kernel and image against SHA-256
   sums written with the slot (`slot-a/dmrsums.env`). A slot that fails is
   skipped. A card without sums boots unchecked.

**Boot order.** Choose it on **Site and Pi setup** (default for all Pis) and
per device on the device page (empty means the site default). The six
orders of **Network (PXE)**, **Slot 1** and **Slot 2** are offered; the
default is Network, Slot 1, Slot 2. The agent writes the order to the card
(`dmrboot.env`) at the next card update; **Update SD card now** on the
device or on the Pi's own maintenance page does it right away.

![Device page: role and boot order](docs/screenshots/device-editor.png)

**Pi card tools.** The Pi's maintenance page has an **SD card** box:
*Scan for card*, *Update now* and *Rebuild whole card*. The same actions are
on the device page. After an update the agent reports the card's state, boot
order and slot versions, shown under "SD card for this Pi".

![SD card box on the device page](docs/screenshots/sd-card-box.png)

**If something goes wrong**

- The card is found as `/dev/mmcblk0`, `mmcblk1` or `mmcblk2` (with the `mmc`
  overlay it is `mmcblk2`). The slot has no card-detect switch, so the agent
  re-scans the controller every 20 seconds while no card is seen.
- If the Pi has no wired network 3 minutes after boot it reboots; after 2
  minutes without contact it writes `dmrboot-log.txt` (dmesg, interfaces,
  USB, agent log) to the card for you to read on another machine.
- If a Pi hands over from U-Boot network boot and never checks in, the server
  stops serving it the U-Boot path (audit entry `uboot-fallback`) and it
  boots by the firmware route until a newer image.
- If U-Boot cannot find a card and cannot reach the server, it keeps trying
  the network for about a minute, then restarts and starts over.
- A card switches over once every image on it contains `u-boot.bin`. For an
  existing card press **Rewrite whole card** on the device page.
- The Pi 4 and Pi 5 do not need this: set their EEPROM to network first, then
  SD (`BOOT_ORDER=0xf12`).
- The device tree comes from the card's slot, so after a big kernel change it
  can be one image older than the kernel that U-Boot downloads.

## Boot log

The Boot log page lists every file a Pi asks for while it boots over the
network (TFTP and HTTP) and how each request ended: sent, not found, timeout
or aborted. The top table shows the last boot attempt per Pi and where it
stopped. A Pi that fails to boot never starts its agent, so this is where its
problems show. No rows while a Pi boots means its requests do not reach the
server (check the router's next-server and option 43, the TFTP address and
UDP 69). Entries are kept for 30 days and can be cleared in Site settings.

While a Pi boots, the Devices page and the Boot log show **Booting N%**: how
much of what it needs (start file, kernel, first stage, full image) has been
sent, then "Starting Linux" until its agent checks in, or Stalled / Boot failed
with the file it stopped at. TFTP progress is exact; HTTP progress is what the
server has handed to the network. Files the firmware checks for but does not
need (autoboot.txt, recovery.elf, bootsig.bin, dt-blob.bin...) show as
"optional", not as problems.

## Telegram alerts for builds

With Telegram set up in Site settings, the server sends a message when a boot
image build finishes or fails (tick box there, on by default).

## Building on another machine

The builder can run on a faster machine anywhere that reaches the server's
public URL over HTTP. On Boot images → Builders → "Remote builder", click
"Create a token". The page shows one command; paste it on the other machine
as root (Docker with the Compose plugin must be installed). It downloads the
builder source from this server, builds the builder image there (several
minutes, once) and starts it. No GitHub or registry login is needed. Run the
same command again to update that machine after the server changes.

The builder takes builds from the queue, streams its log to the build page and
uploads the finished image, which shows up as if built locally. The server must
be rebuilt (`docker compose build`) once so its image carries a copy of the
source for this.

The local builder (the `builder` service in this compose file) keeps working
as before. Both can run at once; "New builds run on" picks any free builder,
this server only, remote builders only, or one named builder. Removing the
token disconnects remote builders.

## Importing a Pi-Star backup

On a device page, "Import a Pi-Star backup" reads the zip from Pi-Star's
Configuration → Backup/Restore: callsign, IDs (including 8-9 digit hotspot
IDs), frequencies, location, modem settings and levels, DMR master (direct,
or the first enabled DMRGateway network), P25 NAC and talkgroup, and the
screen. It fills the form; nothing is saved until you press Save. Only the
mmdvmhost, dmrgateway, p25gateway and hostname files are read; Wi-Fi and
the rest of the zip are ignored and not kept. Modes not supported here
(D-Star, YSF, NXDN, POCSAG, FM) are listed as skipped.

## Build progress

A running build's page shows a percentage and, once packages start
finishing, an estimate of the time left. Packages already compiled in the
builder cache are not counted.

## Clearing logs

Site settings → Clear logs: Pi program logs, last heard, finished build logs
and the audit log, all or only entries older than N days.

## Modem firmware

The **Modem firmware** page flashes boards remotely. It holds a board
profile for each board Pi-Star can flash, and you can add custom profiles
and upload firmware files. GPIO boards use the STM32 serial bootloader:
the agent drives BOOT0 and RESET through the GPIO character device, then
runs `stm32flash`. USB boards use `upload-reset` and `dfu-util`. A
**maintenance page** on the Pi can be opened for a short window from the
admin UI. It needs a one-time password, is reachable from the site LAN
only, and can detect and flash the modem. It never edits configuration.

Some boards need a jumper set or a pad closed before their bootloader
answers. That can't be done remotely, and a wrong profile can leave a board
unusable.

## Security notes

- Boot files are not secret and TFTP is unauthenticated: run it inside the
  WireGuard tunnels only.
- Enrollment is keyless. A serial number identifies a Pi but proves nothing,
  so every device needs your approval. A pending Pi receives no passwords.
  Use **Allowed site networks**, the rate limits and the optional shared key
  on the Enrollment page.
- Approval pins the MAC address. The optional "approved devices must call
  from their own static address" rule also checks the source address.
- Give each Pi its own master password where the master supports it.
- The Pi's status page is read-only and shows no passwords. Root has no
  password; SSH and the console accept only the login set in the admin UI,
  and SSH is off until you enable it.
- A Pi only writes an SD card that is blank or was written by this system.
  With "Include the master password on this device's SD image" off (the
  default), the cards it writes hold no master password.
- The login's password hash, keys and the Pi's host key travel in the agent
  API like the master password does: keep that API inside the tunnels.

## Development

```sh
# Once per clone: check formatting and clippy before every push, like CI does.
git config core.hooksPath .githooks
cargo test
cargo clippy --all-targets
# Agent on a development machine (no network changes, local stand-ins):
DMRBOOT_SERVER=http://127.0.0.1:8082 DMRBOOT_SERIAL=9f3a21c7 DMRBOOT_MAC=dc:a6:32:00:12:ab \
DMRBOOT_APPLY_NETWORK=0 DMRBOOT_STATUS_BIND=127.0.0.1:18080 cargo run -p dmrboot-agent
```

Agent overrides: `DMRBOOT_CMDLINE`, `DMRBOOT_BOOT_DIR`, `DMRBOOT_RELEASE_FILE`,
`DMRBOOT_MMDVMHOST`, `DMRBOOT_DMRGATEWAY`, `DMRBOOT_P25GATEWAY`,
`DMRBOOT_STATUS_BIND`, `DMRBOOT_MODEL`, `DMRBOOT_MQTT`, and for SSH
`DMRBOOT_ETC`, `DMRBOOT_HOME`, `DMRBOOT_SSH_PORT`, `DMRBOOT_DROPBEAR`.

Layout: `crates/core` (shared types, config generation, validation),
`crates/server` (boot server), `crates/agent` (runs on the Pi),
`crates/builder` (image builder service), `os/` (Buildroot tree and the
builder container).

## Status

See [docs/STATUS.md](docs/STATUS.md) for what has been tested and what still
needs real hardware.

## EEPROM recovery utilities (Pi 4 / Pi 5)

See [EEPROM-NOTES.md](EEPROM-NOTES.md) for the optional administrator recovery-card generator, device EEPROM readback, and deployment limitations.
