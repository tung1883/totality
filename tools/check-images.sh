#!/bin/sh
# Runs apfsck, an APFS checker written independently of this program, on every image in a folder.
# Fails if any image fails or if there is none.
# Usage: tools/check-images.sh folder
set -u
count=0
failed=0
for image in "$1"/*.img; do
    [ -e "$image" ] || break
    count=$((count + 1))
    if apfsck -cw "$image"; then
        echo "ok      $image"
    else
        echo "FAILED  $image"
        failed=$((failed + 1))
    fi
done
echo "$count images checked, $failed failed"
[ "$count" -gt 0 ] && [ "$failed" -eq 0 ]
