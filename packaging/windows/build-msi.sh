#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../.."
arch="${1:-x64}"
case "$arch" in
    x64) executable=WINDOWS.exe; template=x64 ;;
    arm64) executable=WINDOWS_ARM64.exe; template=Arm64 ;;
    *) printf 'Usage: %s [x64|arm64]\n' "$0" >&2; exit 2 ;;
esac
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' Cargo.toml)
package="LAUNCHER/N4TSUCLIP-Setup-$version-$arch.msi"

wixl --ext ui -a x64 -D "AppVersion=$version" -D "Executable=$executable" \
    -o "$package" packaging/windows/installer.wxs
if [[ "$arch" == arm64 ]]; then
    # shortcut: wixl 0.106 only writes x64 metadata, use native ARM64 output when packaged.
    msibuild "$package" -s "N4TSUCLIP Windows Installer" N4TSUCLIP "$template;1033"
fi
msiinfo suminfo "$package" | grep -Fx "Template: $template;1033"
python3 packaging/windows/check-tab-order.py "$package"
