#!/usr/bin/env bash
set -euo pipefail

if [[ "$(uname -s)" != Darwin ]]; then
    printf '%s\n' 'Build the N4TSUCLIP app bundle on macOS.' >&2
    exit 1
fi

cd -- "$(dirname -- "$0")/.."
cargo build --release --locked
app_bundle="dist/N4TSUCLIP.app"
install -d "$app_bundle/Contents/MacOS"
install -m 644 packaging/macos/Info.plist "$app_bundle/Contents/Info.plist"
install -m 755 target/release/n4tsuclip "$app_bundle/Contents/MacOS/n4tsuclip"
codesign --force --sign - "$app_bundle"
printf '%s\n' "$app_bundle"
