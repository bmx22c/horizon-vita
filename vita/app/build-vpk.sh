#!/usr/bin/env bash
# Builds the PS Vita programs in this folder and packs each as a VPK here:
#   horizon-vita-probe.vpk    (HZNV00001) the hardware probe
#   horizon-gxm-bringup.vpk   (HZNV00003) the first frames through sceGxm
# Needs Rust nightly (rust-src) and VitaSDK; VITASDK defaults to ~/vitasdk.
set -euo pipefail
cd "$(dirname "$0")"
export VITASDK="${VITASDK:-$HOME/vitasdk}"
export PATH="$VITASDK/bin:$PATH"
export CC_armv7_sony_vita_newlibeabihf=arm-vita-eabi-gcc
export AR_armv7_sony_vita_newlibeabihf=arm-vita-eabi-ar
TARGET=armv7-sony-vita-newlibeabihf
cargo +nightly build --release -Z build-std=std,panic_abort --target "$TARGET"
OUT="target/$TARGET/release"
pack() { # binary, title id, title, vpk
    vita-elf-create "$OUT/$1.elf" "$OUT/$1.velf"
    vita-make-fself -s -c "$OUT/$1.velf" "$OUT/$1-eboot.bin"
    vita-mksfoex -s TITLE_ID="$2" -d ATTRIBUTE2=12 "$3" "$OUT/$1-param.sfo"
    vita-pack-vpk -s "$OUT/$1-param.sfo" -b "$OUT/$1-eboot.bin" "$4"
    ls -l "$4"
}
pack horizon-vita HZNV00001 "Horizon Vita Probe" horizon-vita-probe.vpk
pack gxm-bringup HZNV00003 "Horizon GPU Bring-up" horizon-gxm-bringup.vpk
