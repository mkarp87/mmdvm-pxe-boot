DMR endpoint - Pi 3B+ network-boot card
=======================================

This card makes a Raspberry Pi 3B+ boot from the network every time.

It holds only bootcode.bin (taken from boot image {VERSION}). The Pi 3B+
always reads the SD card first; this bootcode.bin then boots the Pi over
Ethernet from the boot server:

    {SERVER}

There is no operating system on this card and nothing is ever written to
it. Leave it in the Pi. Without it, the Pi 3B+ uses the network boot built
into its chip, which is older and less reliable.

Trade-off: with this card the Pi cannot start while the boot server is
unreachable. For a Pi that must come up on its own during an outage, use
that device's own SD card from the admin UI instead.
