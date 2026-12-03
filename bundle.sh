#!/bin/sh
# Builds dterm.app in this folder.
set -e
cd "$(dirname "$0")"
cargo build --release
app=dterm.app/Contents
rm -rf dterm.app
mkdir -p "$app/MacOS" "$app/Resources"
cp icon/dterm.icns "$app/Resources/dterm.icns"
cp target/release/dterm "$app/MacOS/dterm"
cat > "$app/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>dterm</string>
  <key>CFBundleDisplayName</key><string>dterm</string>
  <key>CFBundleIdentifier</key><string>local.dterm</string>
  <key>CFBundleExecutable</key><string>dterm</string>
  <key>CFBundleIconFile</key><string>dterm</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.2.0</string>
  <key>CFBundleVersion</key><string>2</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - dterm.app
echo "Built $(pwd)/dterm.app"
