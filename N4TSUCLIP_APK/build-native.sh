#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
ndk="${ANDROID_NDK_HOME:-$sdk/ndk/30.0.16248370}"
output="${1:?Pass the JNI library output directory}"
abi="${2:-all}"
toolchain=("$ndk"/toolchains/llvm/prebuilt/*/bin)
if [[ ! -x "${toolchain[0]}/llvm-ar" ]]; then
    echo "Set ANDROID_NDK_HOME to an installed Android NDK." >&2
    exit 1
fi

build() {
    local android_abi="$1" rust_target="$2" clang_target="$3"
    if [[ "$abi" != all && "$abi" != "$android_abi" ]]; then
        return
    fi
    local cc="${toolchain[0]}/$clang_target""24-clang"
    local target_var="${rust_target//-/_}"
    env "CC_$target_var=$cc" "AR_$target_var=${toolchain[0]}/llvm-ar" \
        "RANLIB_$target_var=${toolchain[0]}/llvm-ranlib" \
        "CARGO_TARGET_${target_var^^}_LINKER=$cc" \
        "CARGO_TARGET_${target_var^^}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384" \
        CARGO_PROFILE_RELEASE_STRIP=symbols \
        cargo build --manifest-path "$root/Cargo.toml" --locked --release --package n4tsuclip-android \
            --target-dir "$root/target/android" --target "$rust_target"
    install -D -m 644 "$root/target/android/$rust_target/release/libn4tsuclip_android.so" \
        "$output/$android_abi/libn4tsuclip_android.so"
}

build arm64-v8a aarch64-linux-android aarch64-linux-android
build armeabi-v7a armv7-linux-androideabi armv7a-linux-androideabi
build x86_64 x86_64-linux-android x86_64-linux-android
