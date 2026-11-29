#!/bin/sh
# Builds dterm.app and packs it into a drag-to-install disk image.
set -e
cd "$(dirname "$0")"
./bundle.sh
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="dterm-$version.dmg"
stage=$(mktemp -d)
cp -R dterm.app "$stage/"
ln -s /Applications "$stage/Applications"
rm -f "$out"
hdiutil create -volname dterm -srcfolder "$stage" -ov -format UDZO "$out" >/dev/null
rm -rf "$stage"
echo "Built $(pwd)/$out"
