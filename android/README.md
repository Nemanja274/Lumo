# Building Lumo for Android

Lumo supports Android phones, Android TVs, and projectors — both 64-bit (`arm64-v8a`) and 32-bit (`armeabi-v7a`) devices.

## Prerequisites

- **Android Studio** (or Android command-line tools) with **Android SDK Platform 37**, Build-Tools, and **NDK (Side by side)**
- **JDK 17+** (included with Android Studio)
- **Git** in `PATH`
- **Rust** (`rustup`) — the build script installs the Android targets and `cargo-ndk` automatically

## Building on Windows

1. Install Android Studio and make sure **Android SDK Platform 37** and **NDK (Side by side)** are installed in SDK Manager.
2. Install Rust from https://rustup.rs.
3. Open `android/` and run `build.cmd` (or `.\build.ps1` in PowerShell).
   - For a faster 64-bit-only build: `.\build.ps1 -Pabis=arm64-v8a`

## Building on Linux

```bash
cd android
./build.sh
```

> **Android Studio note:** Always open the `android/` subfolder (where `settings.gradle.kts` lives), not the root repository folder.

## Output APKs

Release APKs are written to `android/app/build/outputs/apk/release/`:

- `app-arm64-v8a-release.apk` — 64-bit phones, TVs, and boxes
- `app-armeabi-v7a-release.apk` — 32-bit TV boxes and projectors
- `app-universal-release.apk` — combined APK for both architectures

Install directly over USB with:

```bash
adb install -r app/build/outputs/apk/release/app-arm64-v8a-release.apk
```
