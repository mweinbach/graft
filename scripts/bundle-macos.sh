#!/bin/bash
# Builds dist/Graft.app and dist/Graft.dmg for this Mac's architecture.
#
# SIGN_IDENTITY   codesign identity; without one the app is signed ad hoc, for this Mac only.
# NOTARY_PROFILE  notarytool keychain profile (xcrun notarytool store-credentials); needs a
#                 Developer ID SIGN_IDENTITY. Notarizes and staples the app and the DMG.
set -euo pipefail
cd "$(dirname "$0")/.."

identity=${SIGN_IDENTITY:--}
profile=${NOTARY_PROFILE:-}
if [[ -n $profile && $identity == - ]]; then
  echo 'bundle-macos.sh: NOTARY_PROFILE needs a Developer ID SIGN_IDENTITY' >&2
  exit 2
fi

export MACOSX_DEPLOYMENT_TARGET=13.0
target=${CARGO_TARGET_DIR:-target}
cargo build --locked --release --bin graft --target-dir "$target"
version=$(cargo metadata --locked --no-deps --format-version 1 | plutil -extract packages.0.version raw -o - -)
bundle_id=$(sed -n 's/^identifier = "\(.*\)"$/\1/p' rune.toml)

mkdir -p dist
work=$(mktemp -d dist/.bundle.XXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/image/Graft.app"
mkdir -p "$app/Contents/MacOS"
cp "$target/release/graft" "$app/Contents/MacOS/graft"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Graft</string>
  <key>CFBundleDisplayName</key><string>Graft</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>graft</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>${version%%[-+]*}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
plutil -lint -s "$app/Contents/Info.plist"

if [[ $identity == - ]]; then
  codesign --force --sign - "$app"
else
  codesign --force --sign "$identity" --timestamp --options runtime "$app"
fi
codesign --verify --deep --strict "$app"

notarize() { # <file to submit> <file to staple>
  # notarytool exits 0 for a rejected submission, so check the status it reports.
  local status
  status=$(xcrun notarytool submit "$1" --keychain-profile "$profile" --wait --output-format plist |
    plutil -extract status raw -o - -)
  [[ $status == Accepted ]] || { echo "bundle-macos.sh: notarization of $2: $status" >&2; exit 1; }
  xcrun stapler staple "$2"
}
if [[ -n $profile ]]; then
  ditto -c -k --keepParent "$app" "$work/app.zip"
  notarize "$work/app.zip" "$app"
fi

ln -s /Applications "$work/image/Applications"
hdiutil create -quiet -fs HFS+ -format UDZO -volname Graft -srcfolder "$work/image" "$work/Graft.dmg"
if [[ $identity != - ]]; then codesign --force --sign "$identity" --timestamp "$work/Graft.dmg"; fi
if [[ -n $profile ]]; then notarize "$work/Graft.dmg" "$work/Graft.dmg"; fi

rm -rf dist/Graft.app
mv "$app" dist/Graft.app
mv -f "$work/Graft.dmg" dist/Graft.dmg
echo "Built dist/Graft.app and dist/Graft.dmg ($version)"
