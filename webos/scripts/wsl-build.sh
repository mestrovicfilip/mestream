#!/bin/bash
# Builds from Windows through WSL: copies the project onto the Linux disk
# (building on the Windows disk is slow), builds there and brings the
# package back to webos/dist.
#
#   wsl -d Ubuntu -u root -- bash /mnt/c/.../webos/scripts/wsl-build.sh [install]
set -eu
SOURCE="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$HOME/mestream"
# Keep Windows programs (its npm, for one) out of the way.
export PATH="$HOME/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

mkdir -p "$WORK"
rsync -a --delete \
    --exclude .git --exclude /target --exclude /dist --exclude '*.h264' \
    --exclude /webos/.toolchain --exclude /webos/target --exclude /webos/dist \
    "$SOURCE/" "$WORK/"

cd "$WORK/webos"
chmod +x build.sh scripts/gcc.sh
./build.sh "$@"

mkdir -p "$SOURCE/webos/dist"
cp dist/*.ipk "$SOURCE/webos/dist/"
