# Lumo 2.0

Stremio addon klijent (filmovi i serije, torrent strim, titlovi sa auto-sinhronizacijom,
preskakanje uvoda, Moja lista, kalendar epizoda, preuzimanja, Stremio nalog) — prepisan u Rust.
Jedan kod za Windows, Linux (CachyOS) i Android (telefon, TV, projektor).

- Interfejs: Slint (na računaru femtovg/OpenGL, na Androidu Skia/OpenGL ES)
- Plejer: libmpv (render API, video ispod interfejsa), hardversko dekodiranje
- Jezgro (`core/`): addoni, Stremio sinhronizacija, biblioteka, titlovi, auto-sinhronizacija,
  prepoznavanje uvoda, torrent engine (librqbit) i lokalni server, preuzimanja, automatsko
  ažuriranje putem GitHub Releases
- Podaci su u istim fajlovima kao u verziji 1.x (prelazak bez gubitka podešavanja i liste)

## Instalacija

Gotove instalacije za Windows, CachyOS / Linux i Android dostupne su na
[GitHub Releases](https://github.com/Nemanja274/Lumo/releases). Aplikacija sama proverava novije
verzije pri pokretanju (uz ručnu proveru na dnu Podešavanja).

### Windows 10/11 (64-bit)

`Lumo-2.0.0-Setup.exe` — instalira za tvog korisnika (bez administratora) u
`%LOCALAPPDATA%\Programs\Lumo`, pravi prečice i tokom instalacije preuzima `libmpv-2.dll`
(mpv za Windows, shinchiro build). Ako se libmpv ne preuzme (nema interneta), kasnije:
Start meni → Lumo → Preuzmi libmpv. Verzija 1.x (Python) u istom folderu se zamenjuje;
podešavanja i biblioteka (`%APPDATA%\Lumo`) ostaju.

### CachyOS / Arch Linux

```bash
tar xzf lumo-2.0.0-linux-x86_64.tar.gz
cd lumo-2.0.0-linux-x86_64
./install.sh            # za tvog korisnika (~/.local/bin/lumo + prečica u meniju)
# ili, za sve korisnike:  makepkg -si
```

Skripta instalira `mpv` (pacman) ako ga nema i bira verziju programa za procesor:
`x86-64-v3` (AVX2, kao CachyOS optimizovani paketi) ili osnovnu `x86-64`. Stara Python verzija
(`~/.local/share/lumo-app`) se uklanja; podaci (`~/.config/lumo`) ostaju.

### Android

Vidi [android/README.md](android/README.md): `cd android && ./build.sh` pravi APK za 64-bitne
(arm64-v8a) i 32-bitne (armeabi-v7a) uređaje.

## Brzina i memorija (2.0 prema 1.7.1)

Ista mašina, isti podaci i addon, prozor 1100×640, Linux (Xvfb, crtanje procesorom — bez grafičke
karte; na pravom računaru apsolutni brojevi za RAM zavise od grafičkog drajvera):

|                                   | 1.7.1 (Python/Qt)        | 2.0 (Rust/Slint)      |
|-----------------------------------|--------------------------|-----------------------|
| prozor se pojavi                  | 0,46–0,68 s              | 0,13–0,24 s           |
| procesor do učitane početne       | 0,9–1,1 s                | 0,4–0,5 s             |
| RAM (PSS), početna                | ~307 MB                  | ~167 MB               |
| RAM posle pregledanja redova      | ~316 MB                  | ~176 MB               |
| procesor u mirovanju              | 0 %                      | 0 %                   |
| veličina programa                 | ~470 MB (Python + paketi)| 25 MB (jedan fajl)    |

Po uređaju:

- **Windows**: jedan `lumo.exe` bez dodatnih biblioteka (osim libmpv), DPI po monitoru, "segment
  heap" (manje RAM-a), video preko libmpv (hardversko dekodiranje).
- **CachyOS / Linux**: posebna verzija za x86-64-v3 (AVX2), manje malloc arena (manje RAM-a),
  Wayland app_id (ikona u traci), libmpv iz sistema.
- **Android telefon / TV / projektor**: Skia preko OpenGL ES (GPU), MediaCodec dekodiranje,
  `profile=fast` za slabije čipove, bafer prema RAM-u, poseban APK za 32-bitne uređaje,
  nekompresovane biblioteke u APK-u (brže pokretanje, manje mesta).

## Kad nešto ne radi

Pokreni Lumo sa uključenim dnevnikom, ponovi problem i pošalji fajl `lumo.log`:

- Linux: `LUMO_DEBUG=1 lumo` → `~/.cache/lumo/lumo.log`
- Windows (PowerShell): `$env:LUMO_DEBUG=1; & "$env:LOCALAPPDATA\Programs\Lumo\lumo.exe"` →
  `%LOCALAPPDATA%\Lumo\cache\lumo.log`

## Pravljenje iz izvornog koda

```bash
cargo build --release -p lumo                       # Linux
RUSTFLAGS="-C target-cpu=x86-64-v3" cargo build --release -p lumo   # Linux, AVX2
# Windows sa Linuxa (mingw-w64 + nsis):
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu -p lumo
cd windows && makensis -DVERSION=2.0.0 -DSRC=../target/x86_64-pc-windows-gnu/release lumo.nsi
cargo test -p lumo-core --lib                       # testovi jezgra
```

## Struktura

- `core/` — jezgro bez interfejsa (`lumo-core`)
- `app/` — interfejs (`app/ui/*.slint`), plejer (`app/src/player`), stranice (`app/src/ui`),
  Android deo (`app/src/android.rs`)
- `android/` — Gradle projekat (LumoActivity, servisi, libmpv paket)
- `windows/` — NSIS instalacija i preuzimanje libmpv-a
- `linux/` — install.sh, PKGBUILD, prečica i ikona
- `vendor/` — zakrpljeni librqbit (klizni prozor delova za brže skokove u torrentu) i njegov
  UDP tracker klijent (radi i na sistemu bez IPv6)

Licenca: GPL-3.0-or-later.
