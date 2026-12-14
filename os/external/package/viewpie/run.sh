#!/bin/sh
# /usr/bin/viewpie: load the screen and video decoder drivers, then run the
# program with its own C library and video libraries (see fetch.sh).
for m in vc4 bcm2835-codec rpi-hevc-dec; do
  modprobe -q "$m" 2>/dev/null
done
exec /opt/viewpie/lib/ld-linux-aarch64.so.1 --inhibit-cache \
  --library-path /opt/viewpie/lib /opt/viewpie/viewpie "$@"
