#!/bin/sh
# /usr/bin/viewpie: load the screen and video decoder drivers, then run the
# program with its own C library and video libraries (see fetch.sh).
# A screen driver that fails to load is worth a line in the log; the decoders
# differ between Pi models.
modprobe vc4
for m in bcm2835-codec rpi-hevc-dec; do
  modprobe -q "$m" 2>/dev/null
done
# The screen appears a moment after the driver loads.
n=0
while [ ! -e /dev/dri/card0 ] && [ "$n" -lt 10 ]; do
  n=$((n+1)); sleep 1
done
exec /opt/viewpie/lib/ld-linux-aarch64.so.1 --inhibit-cache \
  --library-path /opt/viewpie/lib /opt/viewpie/viewpie "$@"
