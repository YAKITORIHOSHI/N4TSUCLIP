#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 3 ]]; then
    printf 'Usage: %s amd64|arm64 EXECUTABLE OUTPUT_DIR\n' "$0" >&2
    exit 2
fi

arch=$1
case "$arch" in
    amd64) expected_machine='Advanced Micro Devices X86-64' ;;
    arm64) expected_machine=AArch64 ;;
    *) printf 'Unsupported Debian architecture: %s\n' "$arch" >&2; exit 2 ;;
esac
executable=$(realpath "$2")
output_dir=$(realpath -m "$3")
cd "$(dirname "$0")/../.."

machine=$(LC_ALL=C readelf -h "$executable" | sed -n 's/^ *Machine: *//p')
if [[ "$machine" != "$expected_machine" ]]; then
    printf '%s cannot be packaged as %s (%s)\n' "$executable" "$arch" "$machine" >&2
    exit 1
fi
glibc=$(LC_ALL=C readelf --version-info "$executable" |
    sed -n 's/.*Name: GLIBC_\([0-9.]*\) .*/\1/p' | sort -V | tail -n 1)
if [[ -z "$glibc" ]]; then
    printf 'Could not determine the glibc requirement of %s\n' "$executable" >&2
    exit 1
fi

version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"

install -Dm755 "$executable" "$root/usr/bin/n4tsuclip"
install -Dm644 packaging/linux/com.natsuki.n4tsuclip.desktop "$root/usr/share/applications/com.natsuki.n4tsuclip.desktop"
install -Dm644 crates/app/assets/n4tsuclip.png "$root/usr/share/icons/hicolor/64x64/apps/com.natsuki.n4tsuclip.png"
install -Dm644 src/fonts/Montserrat/OFL.txt "$root/usr/share/doc/n4tsuclip/Montserrat-OFL.txt"
install -d "$root/DEBIAN" "$output_dir"
cat > "$root/DEBIAN/control" <<CONTROL
Package: n4tsuclip
Version: $version
Architecture: $arch
Maintainer: N4TSUKI <126979314+YAKITORIHOSHI@users.noreply.github.com>
Homepage: https://github.com/YAKITORIHOSHI/N4TSUCLIP
Section: net
Priority: optional
Depends: libc6 (>= $glibc), libegl1, libgl1, libwayland-client0, libwayland-cursor0, libx11-6, libxcursor1, libxi6, libxrandr2, libxkbcommon0, libxkbcommon-x11-0
Description: Sync clipboards, conversations, and files across devices
 Connect desktop and Android devices on a local network, a VPN,
 or through the encrypted online relay.
CONTROL
dpkg-deb --root-owner-group --build "$root" "$output_dir/n4tsuclip_${version}_${arch}.deb"
