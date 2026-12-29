#!/bin/sh
# Builds the window into target/native-test, and runs it with the arguments.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
bridge="$root/target/swift"
app="$root/target/native-test/Pliny Native Test.app"

(cd "$root" && cargo xtask swift)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/Fonts"
cp "$here/Info.plist" "$app/Contents/"
cp "$root"/crates/pliny-theme/fonts/sourceserif4/*.ttf "$app/Contents/Resources/Fonts/"
swiftc -O -swift-version 5 -target "$(uname -m)-apple-macosx26.0" -I "$bridge" \
    "$bridge/PlinyBridge.swift" "$here"/Sources/*.swift \
    -L "$bridge" -lpliny_ffi -o "$app/Contents/MacOS/native-test"
codesign --force --sign - "$app"
exec "$app/Contents/MacOS/native-test" "$@"
