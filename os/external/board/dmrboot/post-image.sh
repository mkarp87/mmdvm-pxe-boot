#!/bin/sh
# Assemble the boot image set the boot server serves (and burns onto SD cards):
#   kernel8.img, initramfs.cpio.gz, Raspberry Pi firmware, DTBs, overlays,
#   manifest.json  ->  images/dmrboot-<version>.tar.gz
set -e
BIN="$BINARIES_DIR"
VERSION="$(cat "$TARGET_DIR/etc/dmrboot-release")"
OUT="$BIN/dmrboot-$VERSION"
rm -rf "$OUT"
mkdir -p "$OUT/overlays"
# Gzipped kernel: the firmware unpacks it (as Raspberry Pi OS ships it). About
# a third of the size, which matters for the Pi 3B+'s slow TFTP download.
gzip -9 -n -c "$BIN/Image" > "$OUT/kernel8.img"
cp "$BIN/rootfs.cpio.gz" "$OUT/initramfs.cpio.gz"
cp "$BIN"/rpi-firmware/bootcode.bin "$BIN"/rpi-firmware/start*.elf "$BIN"/rpi-firmware/fixup*.dat "$OUT/"
cp "$BIN"/rpi-firmware/overlays/* "$OUT/overlays/"
cp "$BIN"/*.dtb "$OUT/"
# U-Boot (Pi 3B+ and Pi 4 network boot over HTTP), when the build has it.
if [ -f "$BIN/u-boot.bin" ]; then cp "$BIN/u-boot.bin" "$OUT/u-boot.bin"; fi
# Light network boot: a small first stage (busybox, the few libraries it
# needs, an init script) fetched over TFTP; it downloads the full initramfs
# over HTTP and checks this SHA-256 first.
( cd "$OUT" && sha256sum initramfs.cpio.gz | cut -d' ' -f1 > initramfs.cpio.gz.sha256 )
( cd "$OUT" && sha256sum kernel8.img | cut -d' ' -f1 > kernel8.img.sha256 )
S1="$BIN/stage1-root"
rm -rf "$S1"
mkdir -p "$S1/bin" "$S1/sbin" "$S1/lib" "$S1/proc" "$S1/sys" "$S1/dev" "$S1/tmp" "$S1/run" "$S1/newroot" "$S1/usr/share/udhcpc"
cp -a "$TARGET_DIR/bin/busybox" "$S1/bin/busybox"
for a in sh mount umount mkdir cat cut tr sed head sleep echo wget sha256sum zcat cpio switch_root \
         udhcpc ip ifconfig route hostname rm ls grep touch mktemp; do
  ln -sf busybox "$S1/bin/$a"
done
mkdir -p "$S1/etc"
touch "$S1/etc/resolv.conf"
ln -sf ../bin/busybox "$S1/sbin/ifconfig"
cp "$TARGET_DIR/usr/share/udhcpc/default.script" "$S1/usr/share/udhcpc/default.script"
chmod +x "$S1/usr/share/udhcpc/default.script"
# The libraries busybox needs, found from the binary itself.
NEEDED="$(readelf -d "$TARGET_DIR/bin/busybox" 2>/dev/null | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p')"
[ -n "$NEEDED" ] || NEEDED="libm.so.6 libresolv.so.2 libc.so.6"
for lib in $NEEDED ld-linux-aarch64.so.1; do
  f="$(find "$TARGET_DIR/lib" "$TARGET_DIR/usr/lib" -name "$lib" 2>/dev/null | head -n 1)"
  [ -n "$f" ] || { echo "stage 1: missing $lib" >&2; exit 1; }
  cp -L "$f" "$S1/lib/$lib"
done
mkdir -p "$S1/lib64" && ln -sf ../lib/ld-linux-aarch64.so.1 "$S1/lib64/ld-linux-aarch64.so.1"
install -m 0755 "$(dirname "$0")/stage1/init" "$S1/init"
( cd "$S1" && find . | cpio -o -H newc --owner 0:0 2>/dev/null | gzip -9 ) > "$OUT/stage1.cpio.gz"
echo "stage1.cpio.gz: $(du -h "$OUT/stage1.cpio.gz" | cut -f1)"
# Record exactly what went into this image (read from the Buildroot config).
cfg() { sed -n "s/^$1=\"\(.*\)\"$/\1/p" "$BR2_CONFIG"; }
KERNEL="$(cfg BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION | sed -n 's#.*/linux-\([0-9a-f]\{40\}\)\.tar\.gz#\1#p')"
ROLES=""
add_role() { ROLES="${ROLES:+$ROLES, }\"$1\""; }
[ -x "$TARGET_DIR/usr/bin/MMDVM-Host" ] && add_role mmdvm
[ -x "$TARGET_DIR/usr/bin/analog-system-endpoint" ] && add_role analog_endpoint
[ -x "$TARGET_DIR/usr/bin/readsb" ] && add_role adsb
[ -x "$TARGET_DIR/usr/bin/piaware" ] && add_role flightaware
[ -x "$TARGET_DIR/usr/bin/meshcore-display" ] && add_role meshcore_display
[ -x "$TARGET_DIR/opt/viewpie/viewpie" ] && add_role camera_wall
cat > "$OUT/manifest.json" <<JSON
{
  "version": "$VERSION",
  "built": "$(date -u +%Y-%m-%dT%H:%MZ)",
  "kernel": "$KERNEL",
  "mmdvmhost": "$(cfg BR2_PACKAGE_MMDVM_HOST_VERSION)",
  "dmrgateway": "$(cfg BR2_PACKAGE_DMRGATEWAY_VERSION)",
  "p25gateway": "$(cfg BR2_PACKAGE_P25GATEWAY_VERSION)",
  "mmdvmdisplay": "$(cfg BR2_PACKAGE_MMDVM_DISPLAY_VERSION)",
  "dstargateway": "$(cfg BR2_PACKAGE_DSTARGATEWAY_VERSION)",
  "nxdngateway": "$(cfg BR2_PACKAGE_NXDNGATEWAY_VERSION)",
  "kind": "${DMRBOOT_IMAGE_KIND:-mmdvm}",
  "roles": [$ROLES]
}
JSON
tar -C "$OUT" -czf "$BIN/dmrboot-$VERSION.tar.gz" .
echo "Boot image set: $BIN/dmrboot-$VERSION.tar.gz (upload it on the Boot images page)"
