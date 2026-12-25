#!/usr/bin/env bash
# Lumo 2.0 — instalacija na CachyOS / Arch Linuxu (radi i na drugim distribucijama ako je mpv
# instaliran).
#
#   ./install.sh              instalira ili ažurira Lumo za trenutnog korisnika
#   ./install.sh --uninstall  uklanja aplikaciju (podešavanja i biblioteka ostaju)
#   ./install.sh --purge      uklanja aplikaciju i sve podatke (~/.config/lumo, ~/.cache/lumo)
#
# Šta radi:
#   1. pacman: mpv (libmpv za video) — samo ako nedostaje
#   2. bira verziju programa za ovaj procesor (x86-64-v3 = AVX2, inače osnovna) -> ~/.local/bin/lumo
#   3. ikona i prečica u meniju aplikacija
#   4. uklanja staru Python verziju programa (~/.local/share/lumo-app); podaci ostaju
set -euo pipefail

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${LUMO_BIN_DIR:-$HOME/.local/bin}"
APPS_DIR="$DATA_HOME/applications"
ICON_DIR="$DATA_HOME/icons/hicolor/scalable/apps"
OLD_PY_DIR="$DATA_HOME/lumo-app"

info() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*"; }
fail() { printf '\033[1;31mGREŠKA:\033[0m %s\n' "$*" >&2; exit 1; }

remove_app() {
    rm -f "$BIN_DIR/lumo" "$APPS_DIR/lumo.desktop" "$ICON_DIR/lumo.svg"
    rm -rf "$OLD_PY_DIR"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
}

case "${1:-}" in
    --uninstall)
        remove_app
        info "Lumo je uklonjen. Podešavanja i biblioteka su ostali u ~/.config/lumo."
        exit 0 ;;
    --purge)
        remove_app
        rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/lumo" "${XDG_CACHE_HOME:-$HOME/.cache}/lumo"
        info "Lumo i svi njegovi podaci su uklonjeni."
        exit 0 ;;
    "" ) ;;
    -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
    *) fail "nepoznata opcija: $1 (pogledaj ./install.sh --help)" ;;
esac

if [ "$(id -u)" -eq 0 ] && [ -z "${LUMO_ALLOW_ROOT:-}" ]; then
    fail "pokreni bez sudo (instalira se za tvog korisnika; sudo se traži samo za pacman)."
fi
[ "$(uname -m)" = "x86_64" ] || fail "ovaj paket je za x86_64 računare."

# --- 1. libmpv ----------------------------------------------------------------------------------
have_libmpv() {
    ldconfig -p 2>/dev/null | grep -q 'libmpv\.so\.2' && return 0
    for d in /usr/lib /usr/lib64 /usr/local/lib /usr/lib/x86_64-linux-gnu; do
        [ -e "$d/libmpv.so.2" ] && return 0
    done
    return 1
}
if ! have_libmpv; then
    if command -v pacman >/dev/null 2>&1; then
        info "Instaliram mpv (libmpv za video; traži lozinku za sudo)"
        sudo pacman -S --needed mpv
    else
        fail "nedostaje libmpv (paket mpv). Instaliraj ga preko paket-menadžera pa pokreni ponovo."
    fi
fi
have_libmpv || fail "libmpv.so.2 nije pronađen (paket mpv)."

# --- 2. program za ovaj procesor ----------------------------------------------------------------
supports_v3() {
    # glibc zna nivoe procesora ("x86-64-v3 (supported, searched)")
    for ld in /lib64/ld-linux-x86-64.so.2 /usr/lib/ld-linux-x86-64.so.2; do
        if [ -x "$ld" ] && "$ld" --help 2>/dev/null | grep -q 'x86-64-v3 (supported'; then
            return 0
        fi
    done
    # rezerva: zastavice procesora
    local f
    f="$(grep -m1 '^flags' /proc/cpuinfo 2>/dev/null || true)"
    for x in avx avx2 bmi1 bmi2 fma movbe f16c xsave; do
        case " $f " in *" $x "*) ;; *) return 1 ;; esac
    done
    case " $f " in *" abm "*|*" lzcnt "*) return 0 ;; esac
    return 1
}
if supports_v3 && [ -x "$SRC_DIR/lumo-x86-64-v3" ]; then
    BIN="$SRC_DIR/lumo-x86-64-v3"
    info "Procesor podržava x86-64-v3 (AVX2): koristim optimizovanu verziju"
elif [ -x "$SRC_DIR/lumo-x86-64" ]; then
    BIN="$SRC_DIR/lumo-x86-64"
    info "Koristim osnovnu x86-64 verziju"
elif [ -x "$SRC_DIR/install-cachyos.sh" ]; then
    info "U ovom folderu nema gotovog binarnog fajla — preuzimam najnoviju verziju sa GitHub-a..."
    exec bash "$SRC_DIR/install-cachyos.sh"
else
    fail "nije pronađen lumo-x86-64 u $SRC_DIR (pokreni linux/install-cachyos.sh za automatsko preuzimanje)."
fi

mkdir -p "$BIN_DIR" "$APPS_DIR" "$ICON_DIR"
install -m755 "$BIN" "$BIN_DIR/lumo.new"
mv -f "$BIN_DIR/lumo.new" "$BIN_DIR/lumo"

# --- 3. prečica ---------------------------------------------------------------------------------
install -m644 "$SRC_DIR/lumo.svg" "$ICON_DIR/lumo.svg"
cat > "$APPS_DIR/lumo.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=Lumo
GenericName=Filmovi i serije
Comment=Stremio addoni, torrent strim, titlovi i preskakanje uvoda
Exec="$BIN_DIR/lumo"
Icon=lumo
Terminal=false
Categories=AudioVideo;Video;Player;
Keywords=stremio;film;serija;torrent;
StartupWMClass=lumo
StartupNotify=true
DESK
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q "$DATA_HOME/icons/hicolor" >/dev/null 2>&1 || true

# --- 4. stara (Python) verzija ------------------------------------------------------------------
if [ -d "$OLD_PY_DIR" ]; then
    info "Uklanjam staru Python verziju programa ($OLD_PY_DIR); podešavanja i biblioteka ostaju"
    rm -rf "$OLD_PY_DIR"
fi

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) warn "$BIN_DIR nije u PATH-u: pokreći Lumo iz menija aplikacija (ili dodaj $BIN_DIR u PATH)." ;;
esac
info "Gotovo. Lumo je u meniju aplikacija (ili komanda: lumo)."
