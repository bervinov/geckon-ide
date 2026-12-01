#!/bin/bash
# Builds geckon as a macOS application in dist/.
#
# Usage: scripts/bundle.sh
#
# The result can be dragged into /Applications. If assets/icon.png exists it
# becomes the application's icon.

set -euo pipefail
cd "$(dirname "$0")/.."

NAME="Geckon Code"
IDENTIFIER="io.geckon.code"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
APP="dist/$NAME.app"

cargo build --release

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/geckon "$APP/Contents/MacOS/geckon"

ICON_KEY=""
if [ -f assets/icon.png ]; then
    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT
    swift scripts/icon.swift assets/icon.png "$WORK/icon.png"
    SET="$WORK/icon.iconset"
    mkdir "$SET"
    for size in 16 32 128 256 512; do
        sips -z "$size" "$size" "$WORK/icon.png" --out "$SET/icon_${size}x${size}.png" >/dev/null
        double=$((size * 2))
        sips -z "$double" "$double" "$WORK/icon.png" --out "$SET/icon_${size}x${size}@2x.png" >/dev/null
    done
    iconutil -c icns "$SET" -o "$APP/Contents/Resources/icon.icns"
    ICON_KEY="<key>CFBundleIconFile</key><string>icon</string>"
else
    echo "No assets/icon.png, so the application gets the default icon."
fi

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>$NAME</string>
    <key>CFBundleDisplayName</key><string>$NAME</string>
    <key>CFBundleIdentifier</key><string>$IDENTIFIER</string>
    <key>CFBundleExecutable</key><string>geckon</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$VERSION</string>
    <key>CFBundleVersion</key><string>$VERSION</string>
    <key>LSMinimumSystemVersion</key><string>12.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    $ICON_KEY
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Text files and folders</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.text</string>
                <string>public.source-code</string>
                <string>public.folder</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
PLIST

# An ad-hoc signature, which is what a locally built app needs to launch.
codesign --force --sign - "$APP" >/dev/null 2>&1

echo "Built $APP"
