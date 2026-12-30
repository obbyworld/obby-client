#!/usr/bin/env bash
# Put the library of every target into the Dart package. Fails when target/libraries lacks one.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

package=$(cargo pkgid -p obby-ffi)
version=${package##*[#@]}
prebuilt=bindings/obby-dart/prebuilt
rm -rf "$prebuilt"

# the directory names are the ones hook/build.dart looks for
while read -r target directory library; do
  name="obby-ffi-$version-$target"
  mkdir -p "$prebuilt/$directory"
  tar xzf "target/libraries/$name.tar.gz" --strip-components 2 -C "$prebuilt/$directory" \
    "$name/lib/$library"
done <<TARGETS
aarch64-linux-android      android-arm64               libobby_ffi.so
armv7-linux-androideabi    android-arm                 libobby_ffi.so
x86_64-linux-android       android-x64                 libobby_ffi.so
aarch64-apple-ios          ios-arm64-iphoneos          libobby_ffi.dylib
aarch64-apple-ios-sim      ios-arm64-iphonesimulator   libobby_ffi.dylib
x86_64-apple-ios           ios-x64-iphonesimulator     libobby_ffi.dylib
aarch64-apple-darwin       macos-arm64                 libobby_ffi.dylib
x86_64-apple-darwin        macos-x64                   libobby_ffi.dylib
x86_64-unknown-linux-gnu   linux-x64                   libobby_ffi.so
aarch64-unknown-linux-gnu  linux-arm64                 libobby_ffi.so
x86_64-pc-windows-msvc     windows-x64                 obby_ffi.dll
TARGETS
