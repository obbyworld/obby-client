#!/usr/bin/env bash
# Build the C library for each Rust target given, and pack it with its header into target/libraries.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)/bindings/obby-ffi"

ndk=$(echo "${ANDROID_NDK_HOME:-}"/toolchains/llvm/prebuilt/*/bin)
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$ndk/aarch64-linux-android24-clang"
export CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER="$ndk/armv7a-linux-androideabi24-clang"
export CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER="$ndk/x86_64-linux-android24-clang"
export IPHONEOS_DEPLOYMENT_TARGET=13.0

package=$(cargo pkgid)
version=${package##*[#@]}
libraries=../../target/libraries

for target in "$@"; do
  cargo build --release --target "$target"
  built="../../target/$target/release"

  if [[ "$target" == *android* ]]; then
    alignment=$("$ndk/llvm-readelf" -lW "$built/libobby_ffi.so" | awk '$1 == "LOAD" { print $NF }' | sort -u)
    if [[ "$alignment" != 0x4000 ]]; then
      echo "error: libobby_ffi.so for $target is not aligned to 16 KB pages: ${alignment//$'\n'/ }" >&2
      exit 1
    fi
  fi

  name="obby-ffi-$version-$target"
  rm -rf "${libraries:?}/$name"
  mkdir -p "$libraries/$name/include" "$libraries/$name/lib"
  cp include/obby_ffi.h "$libraries/$name/include/"
  cp ../../LICENSE ../../README.md "$libraries/$name/"
  find "$built" -maxdepth 1 \
    \( -name 'libobby_ffi.*' -o -name 'obby_ffi.dll' -o -name 'obby_ffi.lib' \) \
    -exec cp {} "$libraries/$name/lib/" \;
  tar czf "$libraries/$name.tar.gz" -C "$libraries" "$name"
  rm -r "${libraries:?}/$name"
done
