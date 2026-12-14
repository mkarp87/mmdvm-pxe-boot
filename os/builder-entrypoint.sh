#!/bin/sh
# Builds a boot image set for the RAM-only endpoints. Run by the builder
# service for builds started in the admin UI, or by hand:
#
#   docker run --rm -v ./data:/data -v mmdvm-pxe-cache:/cache mmdvm-pxe-builder build 1.0.0
#
# Mounts (all optional):
#   /cache  downloads and build output; keep it between runs (first build
#           takes an hour or more, later builds a few minutes)
#   /data   the boot server's data folder: the image set is installed into
#           /data/images/<VERSION>/ and shows up on the Boot images page
#   /out    a copy of dmrboot-<VERSION>.tar.gz is written here
#
# Environment (all optional; empty = the default pin in os/external):
#   DMRBOOT_KERNEL_COMMIT      raspberrypi/linux commit (40 hex)
#   DMRBOOT_MMDVMHOST_COMMIT   g4klx/MMDVMHost commit
#   DMRBOOT_DMRGATEWAY_COMMIT  g4klx/DMRGateway commit
#   DMRBOOT_P25CLIENTS_COMMIT  g4klx/P25Clients commit
#   DMRBOOT_MMDVMDISPLAY_COMMIT  g4klx/MMDVM-Display commit
#   DMRBOOT_DSTARGATEWAY_COMMIT  g4klx/DStarGateway commit
#   DMRBOOT_NXDNCLIENTS_COMMIT   g4klx/NXDNClients commit
#   DMRBOOT_ENDPOINT_ZIP       zip of the analog endpoint source (default: the newest
#                              *.zip in /endpoint); no GitHub access needed
#   DMRBOOT_ENDPOINT_TOKEN     alternative: GitHub token that can read
#                              mkarp87/analog-system-endpoint (clones it)
#   DMRBOOT_ENDPOINT_COMMIT    its commit when cloning (default: main)
#   DMRBOOT_IMAGE_KIND         mmdvm (default), adsb, flightaware, analog_endpoint
#                              meshcore_display or camera_wall
#   JOBS                       parallel make jobs (default: number of CPUs)
set -eu

VERSION="${1:-${DMRBOOT_IMAGE_VERSION:-$(date -u +%Y.%m.%d-%H%M)}}"
case "$VERSION" in
  .*|*[!A-Za-z0-9._-]*|"") echo "version must be letters, digits, dot, dash, underscore: $VERSION" >&2; exit 2 ;;
esac
export DMRBOOT_IMAGE_VERSION="$VERSION"

CACHE=/cache
OUT_BR="$CACHE/output"
CONFIG="$OUT_BR/.config"
export BR2_DL_DIR="$CACHE/dl"
JOBS="${JOBS:-$(nproc)}"
mkdir -p "$CACHE" "$BR2_DL_DIR"
BR="make -C /opt/buildroot O=$OUT_BR"

# "=== N/4 title ===" lines and "@@" markers are read by the admin UI for the
# progress bar; keep their format.
step() { printf '\n=== %s ===\n@@time %s\n' "$*" "$(date +%s)"; }
is_commit() { echo "$1" | grep -Eq '^[0-9a-f]{40}$'; }

for v in DMRBOOT_KERNEL_COMMIT DMRBOOT_MMDVMHOST_COMMIT DMRBOOT_DMRGATEWAY_COMMIT DMRBOOT_P25CLIENTS_COMMIT DMRBOOT_MMDVMDISPLAY_COMMIT DMRBOOT_DSTARGATEWAY_COMMIT DMRBOOT_NXDNCLIENTS_COMMIT; do
  eval "val=\${$v:-}"
  if [ -n "$val" ] && ! is_commit "$val"; then
    echo "$v must be a full 40-character commit hash, got: $val" >&2
    exit 2
  fi
done

# A remote builder (DMRBOOT_NO_INSTALL=1) uploads the image itself.
DATA=/data
[ -z "${DMRBOOT_NO_INSTALL:-}" ] || DATA=/nonexistent
if [ -d "$DATA/images" ] && [ -e "$DATA/images/$VERSION" ]; then
  echo "image $VERSION is already installed in /data/images; pick another version" >&2
  exit 2
fi

step "1/4 agent (aarch64, static)"
export CARGO_TARGET_DIR="$CACHE/cargo-target"
export CARGO_HOME="${CARGO_HOME_CACHE:-$CACHE/cargo-home}"
cargo zigbuild --release --locked -p dmrboot-agent --target aarch64-unknown-linux-musl
mkdir -p /src/target/aarch64-unknown-linux-musl/release
cp "$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release/dmrboot-agent" \
   /src/target/aarch64-unknown-linux-musl/release/dmrboot-agent

step "2/4 configuration"
$BR BR2_EXTERNAL=/src/os/external dmrboot_rpi_defconfig >/dev/null

# The prebuilt (Bootlin) cross compiler only runs on x86_64 hosts. On an ARM
# host (Apple Silicon Mac, ARM server) Buildroot builds its own compiler
# instead: about 30-60 extra minutes once, then cached.
HOST_ARCH="$(uname -m)"
if [ "$HOST_ARCH" != x86_64 ] || [ -n "${DMRBOOT_INTERNAL_TOOLCHAIN:-}" ]; then
  echo "host is $HOST_ARCH: building Buildroot's own toolchain"
  sed -i '/^BR2_TOOLCHAIN_EXTERNAL/d' "$CONFIG"
  {
    echo "BR2_TOOLCHAIN_BUILDROOT=y"
    # Headers no newer than the Pi kernel; glibc needs a known version.
    echo "BR2_KERNEL_HEADERS_6_18=y"
    echo "BR2_TOOLCHAIN_BUILDROOT_GLIBC=y"
    echo "BR2_TOOLCHAIN_BUILDROOT_CXX=y"
  } >> "$CONFIG"
  $BR olddefconfig >/dev/null
fi

# Programs for the chosen image type; the base image has only the agent.
KIND="${DMRBOOT_IMAGE_KIND:-mmdvm}"
export DMRBOOT_IMAGE_KIND="$KIND"
echo "image type  $KIND"
addcfg() { for o in "$@"; do echo "$o=y" >> "$CONFIG"; done; }
# Extra kernel options on top of linux.fragment, only for some image types.
LINUX_EXTRA=""
case "$KIND" in
  mmdvm)
    addcfg BR2_PACKAGE_MOSQUITTO BR2_PACKAGE_MOSQUITTO_BROKER BR2_PACKAGE_JSON_FOR_MODERN_CPP \
           BR2_PACKAGE_STM32FLASH BR2_PACKAGE_DFU_UTIL BR2_PACKAGE_MMDVM_HOST \
           BR2_PACKAGE_DMRGATEWAY BR2_PACKAGE_P25GATEWAY BR2_PACKAGE_MMDVM_DISPLAY \
           BR2_PACKAGE_BOOST BR2_PACKAGE_DSTARGATEWAY BR2_PACKAGE_NXDNGATEWAY \
           BR2_PACKAGE_MMDVMCAL ;;
  adsb)
    addcfg BR2_PACKAGE_READSB BR2_PACKAGE_TAR1090 ;;
  flightaware)
    addcfg BR2_PACKAGE_PIAWARE
    # PiAware runs as a tclsh script, so keep the interpreter.
    echo "# BR2_PACKAGE_TCL_SHLIB_ONLY is not set" >> "$CONFIG" ;;
  analog_endpoint)
    ENDPOINT_ZIP="${DMRBOOT_ENDPOINT_ZIP:-}"
    if [ -z "$ENDPOINT_ZIP" ]; then
      ENDPOINT_ZIP="$(ls -t /endpoint/*.zip 2>/dev/null | head -n1 || true)"
    fi
    if [ -z "$ENDPOINT_ZIP" ] && [ -z "${DMRBOOT_ENDPOINT_TOKEN:-}" ]; then
      echo "the analog endpoint image needs the program source: put a zip of it in /endpoint on the builder (the host folder ./endpoint), or save a GitHub token under Site settings" >&2
      exit 2
    fi
    if [ -n "$ENDPOINT_ZIP" ] && [ ! -f "$ENDPOINT_ZIP" ]; then
      echo "endpoint zip not found: $ENDPOINT_ZIP" >&2
      exit 2
    fi ;;
  meshcore_display)
    cargo zigbuild --release --locked -p meshcore-display --target aarch64-unknown-linux-musl
    cp "$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release/meshcore-display" \
       /src/target/aarch64-unknown-linux-musl/release/meshcore-display
    addcfg BR2_PACKAGE_MESHCORE_DISPLAY BR2_PACKAGE_WPA_SUPPLICANT \
           BR2_PACKAGE_WPA_SUPPLICANT_NL80211 BR2_PACKAGE_WIRELESS_REGDB \
           BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI_WIFI
    LINUX_EXTRA=/src/os/external/board/dmrboot/linux-wifi.fragment ;;
  camera_wall)
    # viewpie's release and the video libraries it needs (see fetch.sh).
    sh /src/os/external/package/viewpie/fetch.sh "$CACHE/viewpie/out" "$CACHE/viewpie"
    addcfg BR2_PACKAGE_VIEWPIE BR2_PACKAGE_WPA_SUPPLICANT \
           BR2_PACKAGE_WPA_SUPPLICANT_NL80211 BR2_PACKAGE_WIRELESS_REGDB \
           BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI BR2_PACKAGE_BRCMFMAC_SDIO_FIRMWARE_RPI_WIFI
    echo "BR2_PACKAGE_VIEWPIE_DIR=\"$CACHE/viewpie/out\"" >> "$CONFIG"
    # The screen and decoder drivers are XZ compressed modules. Without this
    # depmod leaves them out of modules.dep and modprobe cannot find them.
    addcfg BR2_PACKAGE_HOST_KMOD BR2_PACKAGE_HOST_KMOD_XZ
    LINUX_EXTRA=/src/os/external/board/dmrboot/linux-wifi.fragment ;;
  *) echo "unknown image type: $KIND" >&2; exit 2 ;;
esac
# Enable them before setting versions: a disabled package has no version line.
$BR olddefconfig >/dev/null
setcfg() { sed -i "s|^$1=.*|$1=\"$2\"|" "$CONFIG"; }
if [ -n "$LINUX_EXTRA" ]; then
  setcfg BR2_LINUX_KERNEL_CONFIG_FRAGMENT_FILES \
    "/src/os/external/board/dmrboot/linux.fragment $LINUX_EXTRA"
fi
if [ -n "${DMRBOOT_KERNEL_COMMIT:-}" ]; then
  setcfg BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION \
    "\$(call github,raspberrypi,linux,$DMRBOOT_KERNEL_COMMIT)/linux-$DMRBOOT_KERNEL_COMMIT.tar.gz"
fi
[ -n "${DMRBOOT_MMDVMHOST_COMMIT:-}" ] && setcfg BR2_PACKAGE_MMDVM_HOST_VERSION "$DMRBOOT_MMDVMHOST_COMMIT"
[ -n "${DMRBOOT_DMRGATEWAY_COMMIT:-}" ] && setcfg BR2_PACKAGE_DMRGATEWAY_VERSION "$DMRBOOT_DMRGATEWAY_COMMIT"
[ -n "${DMRBOOT_P25CLIENTS_COMMIT:-}" ] && setcfg BR2_PACKAGE_P25GATEWAY_VERSION "$DMRBOOT_P25CLIENTS_COMMIT"
[ -n "${DMRBOOT_MMDVMDISPLAY_COMMIT:-}" ] && setcfg BR2_PACKAGE_MMDVM_DISPLAY_VERSION "$DMRBOOT_MMDVMDISPLAY_COMMIT"
[ -n "${DMRBOOT_DSTARGATEWAY_COMMIT:-}" ] && setcfg BR2_PACKAGE_DSTARGATEWAY_VERSION "$DMRBOOT_DSTARGATEWAY_COMMIT"
[ -n "${DMRBOOT_NXDNCLIENTS_COMMIT:-}" ] && setcfg BR2_PACKAGE_NXDNGATEWAY_VERSION "$DMRBOOT_NXDNCLIENTS_COMMIT"
ENDPOINT_BIN=""
if [ "$KIND" = analog_endpoint ]; then
  ENDPOINT_BIN="$CACHE/endpoint/analog-system-endpoint"
  {
    echo "BR2_PACKAGE_ANALOG_SYSTEM_ENDPOINT=y"
    echo "BR2_PACKAGE_ANALOG_SYSTEM_ENDPOINT_BINARY=\"$ENDPOINT_BIN\""
  } >> "$CONFIG"
fi
$BR olddefconfig >/dev/null

if [ -n "$ENDPOINT_BIN" ]; then
  step "analog endpoint program"
  SRC="$CACHE/endpoint-src"
  rm -rf "$SRC"
  if [ -n "$ENDPOINT_ZIP" ]; then
    EXTRACT="$CACHE/endpoint-unzip"
    rm -rf "$EXTRACT"
    mkdir -p "$EXTRACT"
    unzip -q "$ENDPOINT_ZIP" -d "$EXTRACT"
    # GitHub zips wrap everything in one folder; find the Cargo.toml root.
    CARGO_TOML="$(find "$EXTRACT" -maxdepth 3 -name Cargo.toml -not -path '*/target/*' | awk '{ print length, $0 }' | sort -n | head -n1 | cut -d' ' -f2-)"
    [ -n "$CARGO_TOML" ] || { echo "no Cargo.toml in $ENDPOINT_ZIP" >&2; exit 2; }
    mv "$(dirname "$CARGO_TOML")" "$SRC"
    rm -rf "$EXTRACT"
    ENDPOINT_REV="zip-$(sha256sum "$ENDPOINT_ZIP" | cut -c1-12)"
  else
    git clone -q "https://x-access-token:$DMRBOOT_ENDPOINT_TOKEN@github.com/mkarp87/analog-system-endpoint.git" "$SRC"
    [ -n "${DMRBOOT_ENDPOINT_COMMIT:-}" ] && git -C "$SRC" checkout -q "$DMRBOOT_ENDPOINT_COMMIT"
    git -C "$SRC" remote set-url origin https://github.com/mkarp87/analog-system-endpoint.git
    ENDPOINT_REV="$(git -C "$SRC" rev-parse HEAD)"
  fi
  echo "$ENDPOINT_REV" > "$CACHE/endpoint-rev"
  $BR alsa-lib >/dev/null
  STAGING="$($BR -s printvars VARS=STAGING_DIR 2>/dev/null | sed -n 's/^STAGING_DIR=//p')"
  [ -n "$STAGING" ] || STAGING="$OUT_BR/staging"
  (
    cd "$SRC"
    export CARGO_TARGET_DIR="$CACHE/endpoint-target"
    export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR="$STAGING" \
           PKG_CONFIG_PATH="$STAGING/usr/lib/pkgconfig" PKG_CONFIG_LIBDIR="$STAGING/usr/lib/pkgconfig"
    cargo zigbuild --release --locked --target aarch64-unknown-linux-gnu.2.28
  )
  mkdir -p "$CACHE/endpoint"
  cp "$CACHE/endpoint-target/aarch64-unknown-linux-gnu/release/analog-system-endpoint" "$ENDPOINT_BIN"
  echo "endpoint    $ENDPOINT_REV"
fi

cfg() { sed -n "s/^$1=\"\(.*\)\"$/\1/p" "$CONFIG"; }
KERNEL="$(cfg BR2_LINUX_KERNEL_CUSTOM_TARBALL_LOCATION | sed -n 's#.*/linux-\([0-9a-f]\{40\}\)\.tar\.gz#\1#p')"
echo "kernel      $KERNEL"
if [ "$KIND" = mmdvm ]; then
  echo "MMDVM-Host  $(cfg BR2_PACKAGE_MMDVM_HOST_VERSION)"
  echo "DMRGateway  $(cfg BR2_PACKAGE_DMRGATEWAY_VERSION)"
  echo "P25Gateway  $(cfg BR2_PACKAGE_P25GATEWAY_VERSION)"
  echo "MMDVM-Display $(cfg BR2_PACKAGE_MMDVM_DISPLAY_VERSION)"
  echo "DStarGateway $(cfg BR2_PACKAGE_DSTARGATEWAY_VERSION)"
  echo "NXDNGateway $(cfg BR2_PACKAGE_NXDNGATEWAY_VERSION)"
fi

# Rebuild a package from scratch when its source version changed since the
# last build in this cache; everything else is reused.
PINS="$OUT_BR/.dmrboot-pins"
touch "$PINS"
changed() { [ "$(sed -n "s/^$1=//p" "$PINS")" != "$2" ]; }
setpin() {
  if grep -q "^$1=" "$PINS"; then sed -i "s|^$1=.*|$1=$2|" "$PINS"; else echo "$1=$2" >> "$PINS"; fi
}
for entry in "linux=$KERNEL" \
             "readsb=$(cfg BR2_PACKAGE_READSB_VERSION)" \
             "dump1090-fa=$(cfg BR2_PACKAGE_DUMP1090_FA_VERSION)" \
             "mmdvm-host=$(cfg BR2_PACKAGE_MMDVM_HOST_VERSION)" \
             "dmrgateway=$(cfg BR2_PACKAGE_DMRGATEWAY_VERSION)" \
             "p25gateway=$(cfg BR2_PACKAGE_P25GATEWAY_VERSION)" \
             "mmdvm-display=$(cfg BR2_PACKAGE_MMDVM_DISPLAY_VERSION)" \
             "dstargateway=$(cfg BR2_PACKAGE_DSTARGATEWAY_VERSION)" \
             "nxdngateway=$(cfg BR2_PACKAGE_NXDNGATEWAY_VERSION)"; do
  pkg="${entry%%=*}"; ver="${entry#*=}"
  # Not in this image type: leave its cached build alone.
  [ -n "$ver" ] || continue
  if [ -s "$PINS" ] && changed "$pkg" "$ver"; then
    echo "$pkg changed: rebuilding it"
    $BR "$pkg-dirclean" >/dev/null
  fi
  # Record it now, not only after a successful build: a cancelled or failed
  # build keeps its half-compiled work and the next try continues from it.
  setpin "$pkg" "$ver"
done
# Buildroot never removes a package's files from the root filesystem when
# the package is dropped, so when the optional programs change, rebuild the
# root filesystem from the compiled packages (no recompiling).
EXTRAS="kind=$KIND"
if [ "$(sed -n 's/^extras=//p' "$PINS")" != "$EXTRAS" ]; then
  echo "image type changed ($EXTRAS): rebuilding the root filesystem from cached packages"
  rm -rf "$OUT_BR/target"
  find "$OUT_BR/build" -maxdepth 2 -name .stamp_target_installed -delete
  find "$OUT_BR/build" -maxdepth 2 -name .stamp_images_installed -delete
fi
setpin extras "$EXTRAS"
# Invalidate cached configuration when the fragment or base defconfig changes.
for pkg in uboot linux busybox; do
  case "$pkg" in
    uboot) frag=uboot.fragment ;;
    linux) frag=linux.fragment ;;
    busybox) frag=busybox.fragment ;;
  esac
  extra=""
  [ "$pkg" = linux ] && extra="$LINUX_EXTRA"
  # shellcheck disable=SC2086  # an empty $extra must disappear
  fingerprint="$(sha256sum "/src/os/external/board/dmrboot/$frag" /src/os/external/configs/dmrboot_rpi_defconfig $extra | sha256sum | cut -d' ' -f1)"
  if changed "$pkg-fragment" "$fingerprint"; then
    echo "$pkg configuration changed: rebuilding it"
    $BR "$pkg-dirclean" >/dev/null
    setpin "$pkg-fragment" "$fingerprint"
  fi
done
# The agent and the version stamp change every build.
$BR dmrboot-agent-dirclean >/dev/null
# The video libraries are fetched fresh each time, so install them again.
# host-kmod may be cached from a build without XZ support (quick to rebuild).
if [ "$KIND" = camera_wall ]; then
  $BR viewpie-dirclean >/dev/null
  $BR host-kmod-dirclean >/dev/null
fi
rm -f "$OUT_BR"/images/dmrboot-*.tar.gz

step "3/4 Buildroot (kernel, $KIND programs, root filesystem)"
# Packages this build still has to compile (for the progress bar): those in
# the build order without an installed stamp in the cache.
TODO=""
for p in $($BR -s show-build-order 2>/dev/null); do
  built=""
  for st in "$OUT_BR"/build/"$p"-*/.stamp_target_installed "$OUT_BR"/build/"$p"-*/.stamp_host_installed; do
    [ -e "$st" ] && built=1
  done
  [ -n "$built" ] || TODO="$TODO $p"
done
echo "@@todo$TODO"
$BR -j"$JOBS"
# Check the resolved kernel config, not just the requested fragment.
# A missing built-in driver would leave a RAM-only device without Ethernet.
for cfg in "$OUT_BR"/build/linux-*/.config; do
  [ -f "$cfg" ] || { echo "kernel configuration not found" >&2; exit 1; }
  for opt in USB USB_DWCOTG USB_LAN78XX BCMGENET MACB SERIAL_8250 BCM2835_WDT NVMEM NVMEM_SYSFS NVMEM_RMEM; do
    grep -qx "CONFIG_$opt=y" "$cfg" || { echo "required built-in CONFIG_$opt missing in $cfg" >&2; exit 1; }
  done
done
# The camera viewer has no screen without this driver.
if [ "$KIND" = camera_wall ]; then
  grep -qE '/vc4\.ko(\.xz)?:' "$OUT_BR"/target/lib/modules/*/modules.dep \
    || { echo "the vc4 video driver is missing from the image (modules.dep)" >&2; exit 1; }
  grep -qx "CONFIG_FEATURE_SEAMLESS_XZ=y" "$OUT_BR"/build/busybox-*/.config \
    || { echo "busybox cannot load XZ compressed drivers (FEATURE_SEAMLESS_XZ)" >&2; exit 1; }
fi
if [ -n "$ENDPOINT_BIN" ]; then setpin analog-system-endpoint "$(cat "$CACHE/endpoint-rev")"; fi

SET="$OUT_BR/images/dmrboot-$VERSION.tar.gz"
[ -f "$SET" ] || { echo "expected $SET was not produced" >&2; exit 1; }

step "4/4 deliver"
if [ -d /out ]; then
  cp "$SET" /out/
  echo "copied to /out/$(basename "$SET")"
fi
if [ -d "$DATA" ]; then
  TMP="/data/images/.incoming-$VERSION"
  rm -rf "$TMP"
  mkdir -p "$TMP"
  tar -C "$TMP" -xzf "$SET"
  mv "$TMP" "/data/images/$VERSION"
  echo "installed in the boot server as image $VERSION"
  echo "on Boot images: pin a test device to $VERSION, then make it active"
fi
if [ -n "${DMRBOOT_NO_INSTALL:-}" ]; then
  echo "built $SET; the builder uploads it to the server"
elif [ ! -d /out ] && [ ! -d "$DATA" ]; then
  echo "built $SET (mount /data or /out to get it out of the container)"
fi
ls -l "$SET"
