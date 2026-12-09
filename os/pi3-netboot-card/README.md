# Pi 3B+ network-boot card

The Pi 3B+ has no EEPROM bootloader. Its boot order is fixed in the chip:
**SD card first**, then the network. You can't change it in software, so a
Pi 3B+ with a bootable card in it never network-boots.

The fix is a card that holds only `bootcode.bin`. The boot ROM loads it from
the card, and it then boots the Pi over Ethernet. This newer `bootcode.bin`
also carries bug fixes that the 3B+'s built-in network boot lacks, so
network boot gets more reliable.

**No settings file is needed.** `bootcode.bin` boots over the network when the
card has no `start.elf`. The network settings it needs come from the site
router's DHCP server (next-server / option 66 and option 43 `Raspberry Pi
Boot`), the same as for a Pi with no card. See the main README.

## Easiest: download it from the boot server

**Enrollment & SD images → Pi 3B+ network-boot card.** It's a small
`.img.gz` built from the **active** image's `bootcode.bin`, so it always
matches the firmware the server sends. Write it with Raspberry Pi Imager
("Use custom") or balenaEtcher.

When you activate an image with a newer firmware, the old card still works.
Rewrite it only if a firmware release fixes something you need.

## By hand

1. Format a microSD card as **FAT32** (any size).
2. Copy `bootcode.bin` onto it, from either:
   - the active boot image on the server (`data/images/<version>/bootcode.bin`), or
   - https://github.com/raspberrypi/firmware/raw/master/boot/bootcode.bin
3. Optionally copy `README.txt` from this folder so the card explains itself.
4. Do **not** copy `start.elf`, `config.txt`, a kernel or anything else.
   If `start.elf` is on the card, the Pi boots from the card instead.

## Which card for a Pi 3B+?

| Card | Boots from | Server down at power-up | Card is written by the Pi |
| --- | --- | --- | --- |
| No card | Network (built-in ROM code) | Waits | No |
| **Network-boot card** (this) | Network (newer `bootcode.bin`) | Waits | Never |
| Device's own SD card | The card | Comes up on the card's settings | Only to update it |

The network-boot card has the label `DMRNETBOOT`, so the agent's
SD card updates never overwrite it.
