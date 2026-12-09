#!/bin/sh
# One-off build of the RAM-only boot image set with the builder container,
# without the admin UI.
#   os/build.sh [version]
# Output: os/output/dmrboot-<version>.tar.gz
# Needs Docker and about 25 GB of free disk. The first run takes an hour or
# more; downloads and build output are kept in the "mmdvm-pxe-cache-cli" volume.
#
# Kernel or program commits can be overridden, e.g.:
#   DMRBOOT_KERNEL_COMMIT=<40-hex commit> os/build.sh 0.2.0
set -eu
cd "$(dirname "$0")/.."
VERSION="${1:-$(date -u +%Y.%m.%d-%H%M)}"
mkdir -p os/output
docker build -f os/Dockerfile -t mmdvm-pxe-builder .
# Root inside the container so it can write to os/output on the host.
docker run --rm --user 0 \
  -e DMRBOOT_KERNEL_COMMIT -e DMRBOOT_MMDVMHOST_COMMIT -e DMRBOOT_DMRGATEWAY_COMMIT -e DMRBOOT_P25CLIENTS_COMMIT -e DMRBOOT_MMDVMDISPLAY_COMMIT -e DMRBOOT_DSTARGATEWAY_COMMIT -e DMRBOOT_NXDNCLIENTS_COMMIT \
  -v mmdvm-pxe-cache-cli:/cache -v "$PWD/os/output":/out \
  mmdvm-pxe-builder build "$VERSION"
