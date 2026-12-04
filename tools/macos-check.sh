#!/bin/sh
# Writes to an APFS volume made by macOS, then has macOS judge it: fsck_apfs, mount, and compare every file.
# Runs on macOS only. Usage: tools/macos-check.sh path/to/totality-cli
set -eu
cli=$1
work=$(mktemp -d)
image="$work/volume.dmg"
hdiutil create -size 600m -fs APFS -volname Checked -layout NONE -type UDIF "$image" >/dev/null

mkdir -p "$work/source/tree/deeper"
i=0
while [ $i -lt 300 ]; do
    dd if=/dev/urandom of="$work/source/tree/file $i.bin" bs=1 count=$((i * 37 % 4000 + 1)) 2>/dev/null
    i=$((i + 1))
done
dd if=/dev/urandom of="$work/source/tree/deeper/large.bin" bs=1048576 count=40 2>/dev/null

"$cli" put --image "$image" "$work/source/tree" /
"$cli" put --image "$image" "$work/source/tree/deeper" /tree/deeper
"$cli" rm --image "$image" "/tree/file 7.bin"
rm "$work/source/tree/file 7.bin"
cp -R "$work/source/tree/deeper" "$work/source/tree/deeper/deeper"

device=$(hdiutil attach -nomount "$image" | awk 'NR == 1 { print $1 }')
trap 'hdiutil detach "$device" >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
fsck_apfs -n "$device"
hdiutil detach "$device" >/dev/null

mount="$work/mounted"
mkdir "$mount"
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image" >/dev/null
diff -r "$work/source/tree" "$mount/tree"
hdiutil detach "$mount" >/dev/null
echo "macOS accepts the volume and reads back every file"
