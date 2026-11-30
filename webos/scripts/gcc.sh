#!/bin/sh
# The toolchain's gcc, told where its own system libraries are (its built-in
# idea of that path is wrong once unpacked). Used as both the C compiler and
# the linker for the TV build.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SDK="$ROOT/.toolchain/arm-webos-linux-gnueabi_sdk-buildroot"
exec "$SDK/bin/arm-webos-linux-gnueabi-gcc" --sysroot="$SDK/arm-webos-linux-gnueabi/sysroot" "$@"
