#!/usr/bin/env bash
# Builds FileSync.app (and optionally a DMG), the same way CI does.
#
#   scripts/build-macos.sh            # -> dist/FileSync.app
#   scripts/build-macos.sh --install  # ... and copy it to /Applications
#   scripts/build-macos.sh --dmg      # ... and build dist/FileSync-<ver>.dmg (needs `brew install create-dmg`)
set -euo pipefail
cd "$(dirname "$0")/.."

install=false; dmg=false
for a in "$@"; do
  case "$a" in
    --install) install=true ;;
    --dmg) dmg=true ;;
    *) echo "unknown option $a" >&2; exit 2 ;;
  esac
done

version=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
cargo build --release
rel=target/release
app=dist/FileSync.app
rm -rf "$app" "$rel/AppIcon.iconset"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$rel/filesync" "$app/Contents/MacOS/filesync"
"$rel/filesync" --emit-iconset "$rel/AppIcon.iconset"
iconutil -c icns "$rel/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"

plist="$app/Contents/Info.plist"
plutil -create xml1 "$plist"
plutil -insert CFBundleName -string "FileSync" "$plist"
plutil -insert CFBundleDisplayName -string "FileSync" "$plist"
plutil -insert CFBundleIdentifier -string "com.sunipkm.filesync" "$plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundlePackageType -string "APPL" "$plist"
plutil -insert CFBundleExecutable -string "filesync" "$plist"
plutil -insert CFBundleIconFile -string "AppIcon" "$plist"
plutil -insert CFBundleInfoDictionaryVersion -string "6.0" "$plist"
plutil -insert LSMinimumSystemVersion -string "11.0" "$plist"
plutil -insert NSHighResolutionCapable -bool true "$plist"
plutil -insert NSLocalNetworkUsageDescription -string "FileSync finds and connects to your other devices on the local network." "$plist"
plutil -insert NSBonjourServices -array "$plist"
plutil -insert NSBonjourServices.0 -string "_filesync._tcp" "$plist"

# Ad-hoc signature, applied last (anything copied in afterwards invalidates it).
codesign --force --deep --sign - "$app"
echo "Built $app ($version)"

if $install; then
  pkill -x filesync 2>/dev/null || true
  rm -rf /Applications/FileSync.app
  ditto "$app" /Applications/FileSync.app
  echo "Installed /Applications/FileSync.app"
fi

if $dmg; then
  "$rel/filesync" --emit-dmg-background "$rel/dmg-background.png"
  staging=target/dmg-staging; rm -rf "$staging"; mkdir -p "$staging"
  cp -R "$app" "$staging/"
  out="dist/FileSync-$version.dmg"; rm -f "$out"
  create-dmg --volname "FileSync" --background "$rel/dmg-background.png" \
    --window-size 660 400 --icon-size 128 --icon "FileSync.app" 180 170 \
    --app-drop-link 480 170 --no-internet-enable "$out" "$staging"
  echo "Built $out"
fi
