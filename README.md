# Lumo

A clean, lightweight media player for movies and TV shows powered by Stremio addons — built for Windows, Linux, and Android (phones, Android TV, and projectors).

<p align="center">
  <img src="docs/screenshots/home.png" alt="Lumo Home Screen" width="880">
</p>

## About Lumo

Lumo puts your Stremio addons, watchlist, watch history, subtitles, and playback in one fast, distraction-free app. Sign in with your Stremio account to sync your library and addons across devices, or just add the addons you like and start watching right away.

<p align="center">
  <img src="docs/screenshots/detail.png" alt="Movie & Series Details" width="435">
  <img src="docs/screenshots/settings.png" alt="Settings & Privacy" width="435">
</p>

## What it can do

- **Stremio addons & account sync** — Connect your Stremio account to bring over your addons, library, and watch progress automatically, or manage addons locally without an account.
- **Play right away** — Stream torrents or direct HTTPS/Debrid links directly in the built-in player with smooth seeking and smart buffering. If you prefer, you can also hand off playback to an external player (like mpv, VLC, or Just Player) or a local Stremio server.
- **Subtitles that actually stay in sync** — Choose your preferred subtitle languages and let Lumo pick them automatically. If an addon subtitle is slightly early or late, auto-sync listens to the dialogue and lines it up for you on the fly — even across intros and episode breaks.
- **Skip intros** — Detects TV show intros so you can skip them with one click or automatically.
- **Stay on top of your shows** — Continue Watching, My List, a Release Calendar for upcoming episodes, and offline Downloads for watching without internet.
- **Privacy built in** — Privacy mode is turned on by default: it encrypts DNS lookups, hides your device/app fingerprint, and disables torrent seeding, UPnP, and local network discovery. If you want to hide your IP address and location too, you can route Lumo through a SOCKS5 or HTTP proxy (with UDP/DHT leaks blocked) or turn on direct P2P blocking for Debrid/HTTPS-only streaming.
- **Smooth even on older devices** — Designed to feel snappy on desktops, phones, Android TVs, and budget projectors (including 32-bit Android boxes), with full remote-control navigation and an Ultra Performance Mode that turns off UI animations on lower-end hardware.
- **English & Serbian UI** — Switch the interface language anytime from Settings.

## Installation

Download the latest release from **[GitHub Releases](https://github.com/Nemanja274/Lumo/releases/latest)**.

### Windows (10 / 11, 64-bit)

1. Download **`Lumo-x.y.z-Setup.exe`** from the latest release and run it.
2. No administrator rights needed — Lumo installs for your user and automatically sets up everything needed for video playback.
3. Upgrading keeps all of your settings, addons, and library untouched.

### Android (Phone, Android TV & Projectors)

Download the APK that matches your device from the latest release:

- **`Lumo-x.y.z-arm64-v8a.apk`** — most modern phones, tablets, and 64-bit Android TVs/boxes
- **`Lumo-x.y.z-armeabi-v7a.apk`** — older 32-bit TV boxes and projectors
- **`Lumo-x.y.z-universal.apk`** — works on both if you aren't sure

Open the APK on your device to install (allow installing apps from unknown sources if Android asks).

### Linux (CachyOS / Arch & others)

Run one command in your terminal — it installs `mpv` (if missing), downloads the prebuilt binary (automatically picking the `x86-64-v3` AVX2 build on CachyOS), and adds Lumo to your app menu:

```bash
curl -fsSL https://raw.githubusercontent.com/Nemanja274/Lumo/main/linux/install-cachyos.sh | bash
```

Or download **`install-cachyos.sh`** (or **`lumo-x.y.z-linux-x86_64.tar.gz`**) directly from the latest release and run `bash install-cachyos.sh`. To uninstall later, pass `--uninstall` (or `--purge` to also delete local settings).

If you prefer an Arch/CachyOS `pacman` package:

```bash
cd linux && makepkg -si
```

For building Android APKs from source, see [android/README.md](android/README.md).

## Updating

Lumo checks GitHub Releases automatically whenever you open the app. When a new version is available, a small notification appears in the bottom-right corner — click it to download and install the update, or close it if you'd rather update later.

You can also check manually anytime at the bottom of **Settings → Check for updates**.

## Reporting a Bug

If something goes wrong, run Lumo with logging enabled, reproduce the issue, and attach `lumo.log` to a GitHub issue:

- **Windows (PowerShell):** `$env:LUMO_DEBUG=1; & "$env:LOCALAPPDATA\Programs\Lumo\lumo.exe"` → `%LOCALAPPDATA%\Lumo\cache\lumo.log`
- **Linux:** `LUMO_DEBUG=1 lumo` → `~/.cache/lumo/lumo.log`

## License

GPL-3.0-or-later
