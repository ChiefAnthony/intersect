#!/usr/bin/env bash
# Build Intersect and install it as a Mac app (default: /Applications), and refresh the
# command-line copies in ~/.local/bin so both run the same version.
# Usage: scripts/install-app.sh [destination folder]
set -euo pipefail
cd "$(dirname "$0")/.."

dest="${1:-/Applications}"
ui=apps/intersect-ui-rune
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo build --release --locked -p intersect-cli
(cd "$ui" && cargo build --release --locked)

app="$work/Intersect.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$ui/macos/Info.plist" "$app/Contents/Info.plist"
# Not named "Intersect": the disk ignores case, and the daemon beside it is "intersect".
cp "$ui/target/release/intersect-ui-rune" "$app/Contents/MacOS/intersect-ui"
cp target/release/intersect "$app/Contents/MacOS/intersect"
xcrun actool "$ui/macos/AppIcon.icon" --compile "$app/Contents/Resources" --platform macosx \
  --minimum-deployment-target 13.0 --app-icon AppIcon \
  --output-partial-info-plist "$work/icon.plist" >/dev/null
test -f "$app/Contents/Resources/AppIcon.icns"
# What the app updates itself from (see src/update.rs). HTTPS, so it needs no SSH key.
{
  git rev-parse HEAD
  git remote get-url origin | sed 's#^git@github.com:#https://github.com/#'
} >"$app/Contents/Resources/build.txt"
codesign --force --sign - "$app/Contents/MacOS/intersect"
codesign --force --sign - "$app"

# Copy beside the old app first, so a failed copy never leaves a broken one. The old one may be
# running: it keeps its files until it quits.
mkdir -p "$dest"
new="$dest/.Intersect.app.new"
rm -rf "$new"
ditto "$app" "$new"
rm -rf "$dest/Intersect.app"
mv "$new" "$dest/Intersect.app"
touch "$dest/Intersect.app"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister \
  -f "$dest/Intersect.app"

mkdir -p ~/.local/bin
for pair in "target/release/intersect intersect" "$ui/target/release/intersect-ui-rune intersect-ui"; do
  read -r from name <<<"$pair"
  cp "$from" ~/.local/bin/".$name.new"
  mv ~/.local/bin/".$name.new" ~/.local/bin/"$name"
done
echo "Installed $dest/Intersect.app"
