#!/bin/sh
# Collects viewpie (https://github.com/snoack/viewpie) and the libraries it
# needs for the camera wall image:
#   fetch.sh <output dir> <cache dir>
#
# viewpie only decodes in hardware with Raspberry Pi OS's ffmpeg, which
# Buildroot does not build. So this takes viewpie's release package and the
# Debian trixie / Raspberry Pi libraries it links against (signatures checked
# by apt), and keeps them in their own folder with their own C library:
#   <output>/viewpie        the program
#   <output>/lib/           its libraries, including the dynamic loader
#   <output>/versions.txt   what went in
set -eu
OUT=$1
CACHE=$2
HERE=$(cd "$(dirname "$0")" && pwd)

VERSION=${DMRBOOT_VIEWPIE_VERSION:-0.1.1}
SHA256=${DMRBOOT_VIEWPIE_SHA256:-c740c5fe764a54ce66416fabc62a445088e08f4fb9e6275f73fdfc4648e800b6}
DEBIAN_KEYS=${DEBIAN_KEYRING:-/usr/share/keyrings/debian-archive-keyring.gpg}

A=$CACHE/apt
mkdir -p "$A/empty" "$A/state/lists/partial" "$A/cache/archives/partial" "$CACHE"
: > "$A/status"
rm -f "$A"/cache/archives/*.deb

DEB=$CACHE/viewpie_${VERSION}_arm64.deb
if ! echo "$SHA256  $DEB" | sha256sum -c - >/dev/null 2>&1; then
  wget -q -O "$DEB" "https://github.com/snoack/viewpie/releases/download/v$VERSION/viewpie_$VERSION-1_arm64.deb"
  echo "$SHA256  $DEB" | sha256sum -c - >/dev/null || { echo "viewpie $VERSION: wrong checksum" >&2; exit 1; }
fi

cat > "$A/sources.list" <<LIST
deb [signed-by=$DEBIAN_KEYS] http://deb.debian.org/debian trixie main
deb [signed-by=$DEBIAN_KEYS] http://deb.debian.org/debian trixie-updates main
deb [signed-by=$DEBIAN_KEYS] http://security.debian.org/debian-security trixie-security main
deb [signed-by=$HERE/raspberrypi.asc] http://archive.raspberrypi.com/debian trixie main
LIST

apt() {
  apt-get -q -o Dir::Etc::sourcelist="$A/sources.list" -o Dir::Etc::sourceparts="$A/empty" \
    -o Dir::Etc::preferences=/dev/null -o Dir::Etc::preferencesparts="$A/empty" \
    -o Dir::State="$A/state" -o Dir::State::status="$A/status" -o Dir::Cache="$A/cache" \
    -o APT::Architecture=arm64 -o APT::Architectures=arm64 \
    -o Acquire::Languages=none -o Debug::NoLocking=1 -o APT::Sandbox::User= "$@"
}
apt update
apt -y -d --no-install-recommends install libavcodec61 libavformat61 libavutil59 libc6 libgcc-s1

ROOT=$CACHE/root
rm -rf "$ROOT" "$OUT"
mkdir -p "$ROOT" "$OUT/lib"
for d in "$A"/cache/archives/*.deb "$DEB"; do
  dpkg-deb -x "$d" "$ROOT"
done
cp "$ROOT/usr/bin/viewpie" "$OUT/viewpie"
chmod 0755 "$OUT/viewpie"

# Only the libraries the program really links, found by following NEEDED.
needed() { readelf -d "$1" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p'; }
todo="$(needed "$OUT/viewpie") ld-linux-aarch64.so.1"
while [ -n "$(echo $todo)" ]; do
  next=""
  for lib in $todo; do
    [ -e "$OUT/lib/$lib" ] && continue
    found=""
    for f in $(find "$ROOT" -name "$lib" | sort); do
      # A symlink to an absolute path points inside the package tree.
      t=$(readlink "$f" || true)
      case "$t" in /*) f="$ROOT$t" ;; esac
      [ -f "$f" ] && found=$f && break
    done
    [ -n "$found" ] || { echo "viewpie: library $lib is missing" >&2; exit 1; }
    cp -L "$found" "$OUT/lib/$lib"
    chmod 0755 "$OUT/lib/$lib"
    next="$next $(needed "$OUT/lib/$lib")"
  done
  todo=$next
done

{
  echo "viewpie $VERSION"
  for d in "$A"/cache/archives/libav*.deb; do
    echo "$(dpkg-deb -f "$d" Package) $(dpkg-deb -f "$d" Version)"
  done
} > "$OUT/versions.txt"
rm -rf "$ROOT"
cat "$OUT/versions.txt"
echo "viewpie and libraries: $(du -sh "$OUT" | cut -f1)"
