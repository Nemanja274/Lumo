# Lumo 2.0 za Android (telefon, TV, projektor)

Isti Rust kod kao na računaru: interfejs je Slint (crta ga Skia preko OpenGL ES), plejer je mpv
(`libmpv.so` + FFmpeg iz paketa `dev.jdtech.mpv:libmpv`, MediaCodec hardversko dekodiranje).
Java deo (`LumoActivity`, dva servisa) radi samo ono što Android traži od aplikacije.

## Šta treba (jednom)

- Android Studio (ili cmdline-tools) sa: **Android SDK Platform 37**, Build-Tools, **NDK (Side by side)**
- JDK 17 ili noviji (Android Studio ga već ima)
- **Git** u `PATH`-u (za preuzimanje Skia C++ zavisnosti pri prvom 32-bitnom buildu)
- Rust (`rustup`); skripta sama dodaje `aarch64-linux-android`, `armv7-linux-androideabi` i `cargo-ndk`
- Internet pri prvom buildu: Gradle skida `libmpv` sa Maven Central-a, gotovu 64-bitnu Skia biblioteku
  sa GitHub-a, a za 32-bitni `armeabi-v7a` automatski kompajlira Skia iz izvornog koda (na Windows-u
  sam preuzima prenosivi Python 3.12 i Ninja alat ako nisu instalirani) i kešira gotov paket u
  `android/skia-binaries/` kako bi svaki naredni build trajao svega par sekundi.

## Build (Windows 11)

1. Instaliraj **Android Studio**, prođi početni vodič (SDK ide u `%LOCALAPPDATA%\Android\Sdk`), pa u
   **Settings → Languages & Frameworks → Android SDK**:
   - u **SDK Platforms** čekiraj **Android SDK Platform 37**,
   - u **SDK Tools** čekiraj **NDK (Side by side)** → Apply.
2. Instaliraj **Rust** sa https://rustup.rs (`rustup-init.exe`); kad ponudi, pusti da instalira i
   Visual Studio C++ build tools.
3. U folderu `LumoRS\android` pokreni duplim klikom **`build.cmd`** (ili iz PowerShell-a `.\build.ps1`).
   - Za brzi build samo 64-bitne verzije: `.\build.ps1 -Pabis=arm64-v8a`

## Build (CachyOS / Linux)

```bash
cd LumoRS/android
./build.sh
```

APK fajlovi su u `app/build/outputs/apk/release/`:

- `app-arm64-v8a-release.apk` — 64-bitni uređaji (telefon, TV, Magcubic L018)
- `app-armeabi-v7a-release.apk` — 32-bitni uređaji (stariji Android TV, 32-bitni projektori)
- `app-universal-release.apk` — univerzalni APK (oba procesora u jednom paketu)

Prvi kompletan build traje duže (posebno prvi 32-bitni Skia C++ build koji se zatim kešira u
`android/skia-binaries/`). Kasnije, ako je menjan samo Java deo: `./gradlew assembleRelease -PskipRust`.

> **Napomena za Android Studio:** uvek otvaraj podfolder **`LumoRS/android`** (gde je `settings.gradle.kts`),
> a **ne** koreni `LumoRS` folder.

## Instalacija preko stare verzije

Paket je `rs.lumo.tv`, `versionCode` 200 (stara Kotlin verzija je 8). Ako se pravi na istom
računaru kao ranije (isti debug ključ), instalira se preko stare verzije i zadržava sve:
biblioteku, Moju listu, addone, Stremio nalog, preuzimanja i podešavanja (prvo pokretanje prebacuje
podešavanja iz `shared_prefs/lumo.xml` u `prefs.json`). Ako je ključ drugačiji, Android traži da se
stara verzija prvo ukloni (tada se podaci gube — Stremio nalog vraća listu i istoriju posle prijave).

```bash
adb install -r app/build/outputs/apk/release/app-arm64-v8a-release.apk
```

## Kako je napravljeno (za optimizaciju po uređaju)

- Jedna aktivnost (`NativeActivity`), bez AndroidX: mali paket, brzo pokretanje.
- `libmpv` i FFmpeg se na Androidu učitavaju tek pri prvom puštanju videa u ugrađenom plejeru i
  oslobađaju po izlasku iz plejera; kada je aplikacija u pozadini ili sistem javi manjak memorije
  (`onTrimMemory` / `onLowMemory`), keš slika, neaktivni modeli stranica i OpenGL FBO teksture se
  oslobađaju bez gubitka stanja.
- Video: mpv render API u OpenGL ES; `hwdec=mediacodec,mediacodec-copy` (bez kopiranja kad mpv
  ume, inače sa kopiranjem), `profile=fast` za slabije TV čipove, bafer prilagođen Android RAM-u i
  lokalnom torrent kešu.
- Telefon (širina < 600 dp): raspored za telefon; plejer okreće ekran položeno i sakriva trake.
- TV/projektor: daljinski (strelice, OK, nazad, meni) + tasteri za medije (pusti/pauza,
  premotavanje ±30 s, sledeća epizoda, titlovi).
- U pozadini: plejer se pauzira, napredak se čuva (i na Stremio nalog); preuzimanja i torrent za
  eksterni plejer rade uz obaveštenje (servis).
- Podaci: `files/` (isti fajlovi kao ranije), preuzimanja u `Android/data/rs.lumo.tv/files/Movies/Lumo`.
