#!/usr/bin/env bash
# Lumo 2.0 za Android: pravi APK za 64-bitne (arm64-v8a) i 32-bitne (armeabi-v7a) uređaje.
# Potrebno (jednom): Android SDK (Android Studio ili cmdline-tools) sa NDK-om i build-tools,
# JDK 17+, Rust (rustup), python3 (za prvi 32-bitni Skia build).
set -euo pipefail
cd "$(dirname "$0")"

# Android SDK
if [ -z "${ANDROID_HOME:-}" ]; then
  for d in "$HOME/Android/Sdk" "$HOME/Android/sdk" "/opt/android-sdk"; do
    [ -d "$d" ] && export ANDROID_HOME="$d" && break
  done
fi
if [ -z "${ANDROID_HOME:-}" ] || [ ! -d "$ANDROID_HOME" ]; then
  echo "Nije pronađen Android SDK. Instaliraj Android Studio (ili cmdline-tools) i postavi ANDROID_HOME." >&2
  exit 1
fi
export ANDROID_SDK_ROOT="$ANDROID_HOME"
if [ ! -d "$ANDROID_HOME/ndk" ] || [ -z "$(ls -A "$ANDROID_HOME/ndk" 2>/dev/null)" ]; then
  echo "U SDK-u nema NDK-a. Android Studio -> SDK Manager -> SDK Tools -> NDK (Side by side)." >&2
  exit 1
fi
echo "sdk.dir=$ANDROID_HOME" > local.properties

# Rust ciljevi i cargo-ndk
rustup target add aarch64-linux-android armv7-linux-androideabi
command -v cargo-ndk >/dev/null 2>&1 || cargo install cargo-ndk

# Rust biblioteka (interfejs + plejer) za 64-bit i 32-bit, pa APK; libmpv stiže sa Maven Central-a
./gradlew --no-daemon assembleRelease "$@"

echo
echo "Gotovo:"
ls -lh app/build/outputs/apk/release/*.apk
echo "arm64-v8a   = 64-bitni telefon / TV / projektor (Magcubic L018)"
echo "armeabi-v7a = 32-bitni TV / projektor / stariji Android uređaji"
echo "universal   = univerzalni APK (oba procesora u jednom fajlu)"
