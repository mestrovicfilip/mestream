#!/bin/sh
# Builds Mestream for an LG TV and packs it into an installable .ipk.
# Runs on Linux (on Windows: inside WSL, see scripts/wsl-build.sh).
# Needs curl, tar, a C compiler, Rust and npm.
#
#   ./build.sh            build and pack
#   ./build.sh install    also install on the TV set up as "tv" and start it
set -eu
cd "$(dirname "$0")"

SDK_URL="https://github.com/openlgtv/buildroot-nc4/releases/latest/download/arm-webos-linux-gnueabi_sdk-buildroot-x86_64.tar.gz"
SDK="$PWD/.toolchain/arm-webos-linux-gnueabi_sdk-buildroot"
TARGET="armv7-unknown-linux-gnueabi"
APP_ID="com.mestapps.mestream"

if [ ! -x "$SDK/bin/arm-webos-linux-gnueabi-gcc" ]; then
    echo "Fetching the webOS toolchain"
    mkdir -p .toolchain
    curl -fL "$SDK_URL" | tar -xz -C .toolchain
    # The toolchain has to be told where it was unpacked.
    "$SDK/relocate-sdk.sh"
fi

# Libraries with C parts (encryption) are compiled with the same toolchain.
export CC_armv7_unknown_linux_gnueabi="$PWD/scripts/gcc.sh"
export AR_armv7_unknown_linux_gnueabi="$SDK/bin/arm-webos-linux-gnueabi-gcc-ar"
# The Opus sound decoder is built with CMake.
export CMAKE_TOOLCHAIN_FILE_armv7_unknown_linux_gnueabi="$SDK/share/buildroot/toolchainfile.cmake"

rustup target add "$TARGET"
(cd .. && cargo build --release --target "$TARGET")

# Lay the app out the way the TV expects it.
STAGE="target/stage"
rm -rf "$STAGE" dist
mkdir -p "$STAGE/bin" dist
cp "../target/$TARGET/release/mestream" "$STAGE/bin/"
"$SDK/bin/arm-webos-linux-gnueabi-strip" "$STAGE/bin/mestream"
cp packaging/appinfo.json "$STAGE/"
cp ../assets/mestream.png "$STAGE/icon.png"

command -v ares-package >/dev/null || npm install --global @webos-tools/cli
ares-package --no-minify "$STAGE" --outdir dist
ls -l dist

if [ "${1:-}" = "install" ]; then
    ares-install --device tv dist/*.ipk
    ares-launch --device tv "$APP_ID"
fi
