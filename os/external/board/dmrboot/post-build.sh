#!/bin/sh
# Stamp the image version and remove anything that would write to disk.
set -e
TARGET_DIR="$1"
VERSION="${DMRBOOT_IMAGE_VERSION:-dev-$(date -u +%Y%m%d%H%M)}"
echo "$VERSION" > "$TARGET_DIR/etc/dmrboot-release"
# Status page runs on port 80 from the agent; Buildroot's httpd/telnetd are not used.
rm -f "$TARGET_DIR/etc/init.d/S50telnet" "$TARGET_DIR/etc/init.d/S90httpd" "$TARGET_DIR/etc/init.d/S50crond"
# Dropbear is started by the agent with the host key kept on the boot server,
# and only once a login is configured.
rm -f "$TARGET_DIR/etc/init.d/S50dropbear"
# The time comes from the agent (boot server, then ntpd with the site's servers).
rm -f "$TARGET_DIR/etc/init.d/S49ntp"
# Busybox's own S40network (ifupdown) is replaced by ours.
rm -f "$TARGET_DIR/etc/network/interfaces"
