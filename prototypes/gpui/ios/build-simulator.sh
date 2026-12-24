#!/bin/sh
# Builds Pliny.app for the iOS simulator and prints where it is.
set -eu
cd "$(dirname "$0")/.."
target=aarch64-apple-ios-sim
export IPHONEOS_DEPLOYMENT_TARGET=17.0
cargo build --release --target "$target"

app="target/$target/release/Pliny.app"
rm -rf "$app"
mkdir -p "$app/drafts/comments"
cp ios/Info.plist "$app/Info.plist"
cp "target/$target/release/pliny-gpui" "$app/pliny-gpui"
cp ../fixtures/draft-10k.md "$app/drafts/"
cp ../fixtures/.pliny/draft-10k.md.comments.json "$app/drafts/comments/"
# Signed by nobody in particular, which is all a simulator asks for.
codesign --force --sign - "$app"
echo "$PWD/$app"
