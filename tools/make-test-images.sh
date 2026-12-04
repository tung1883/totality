#!/bin/sh
# Makes the two disk images the APFS tests start from, with mkapfs (package apfsprogs, Linux):
#   d_default.img   case-insensitive
#   d_z.img         case- and normalization-sensitive
# Usage: tools/make-test-images.sh [folder]   (default: ./test-images)
set -eu
out=${1:-test-images}
mkdir -p "$out"
make() {
    rm -f "$out/$1"
    truncate -s 512M "$out/$1"
    name=$1
    shift
    mkapfs "$@" "$out/$name"
}
make d_default.img -L TestDefault
make d_z.img -L TestZ -s -z
for image in "$out"/d_default.img "$out"/d_z.img; do
    apfsck -cw "$image"
done
echo "images in $out"
