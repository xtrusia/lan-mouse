#!/bin/bash
# Builds "Lan Mouse Setup.app" with the given lan-mouse binary in the given directory.
set -euo pipefail

[ $# -eq 2 ] || { echo "Usage: $(basename "$0") LAN_MOUSE_BINARY OUTPUT_DIRECTORY" >&2; exit 2; }
repo="$(cd "$(dirname "$0")/../../.." && pwd)"
app="$2/Lan Mouse Setup.app"
resources="$app/Contents/Resources"
[ ! -e "$app" ] || { echo "ERROR: $app already exists" >&2; exit 1; }

mkdir -p "$app/Contents/MacOS" "$resources"
cp "$repo/tools/setup/macos/Info.plist" "$app/Contents/"
cp "$repo/tools/install/install-macos.sh" "$repo/LICENSE" "$resources/"
cp "$1" "$resources/lan-mouse"
swiftc -parse-as-library -O -target arm64-apple-macos13 \
    -o "$app/Contents/MacOS/setup" "$repo/tools/setup/macos/Setup.swift"

iconset="$(mktemp -d)/icon.iconset"
mkdir "$iconset"
svg="$repo/lan-mouse-gtk/resources/de.feschber.LanMouse.svg"
for size in 16 32 128 256 512; do
    sips -s format png -z $size $size "$svg" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -s format png -z $((size * 2)) $((size * 2)) "$svg" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns -o "$resources/icon.icns" "$iconset"

# Publish this exact embedded executable in the terminal archive too.
identity=${LAN_MOUSE_SIGN_IDENTITY:--}
codesign --force --sign "$identity" --timestamp=none --identifier local.lan-mouse-daemon "$resources/lan-mouse"
codesign --force --sign "$identity" --timestamp=none "$app"
codesign --verify --strict "$resources/lan-mouse"
codesign --verify --strict "$app"
