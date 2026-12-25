#!/usr/bin/env bash
# Lumo — one-command installer & updater for CachyOS / Arch Linux (and other x86_64 distros).
#
# Quick install:
#   curl -fsSL https://raw.githubusercontent.com/Nemanja274/Lumo/main/linux/install-cachyos.sh | bash
#
# Options:
#   bash install-cachyos.sh                  Install or update Lumo to the latest release
#   bash install-cachyos.sh --version v2.0.5 Install a specific GitHub release tag
#   bash install-cachyos.sh --uninstall      Remove Lumo (keeps settings & library)
#   bash install-cachyos.sh --purge          Remove Lumo and all local data
set -euo pipefail

REPO="${LUMO_REPO:-Nemanja274/Lumo}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${LUMO_BIN_DIR:-$HOME/.local/bin}"
APPS_DIR="$DATA_HOME/applications"
ICON_DIR="$DATA_HOME/icons/hicolor/scalable/apps"
OLD_PY_DIR="$DATA_HOME/lumo-app"
REQ_TAG=""

info() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }
ok()   { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!!\033[0m %s\n' "$*"; }
fail() { printf '\033[1;31mERROR:\033[0m %s\n' "$*" >&2; exit 1; }

remove_app() {
    rm -f "$BIN_DIR/lumo" "$APPS_DIR/lumo.desktop" "$ICON_DIR/lumo.svg"
    rm -rf "$OLD_PY_DIR"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q "$DATA_HOME/icons/hicolor" >/dev/null 2>&1 || true
}

while [ $# -gt 0 ]; do
    case "$1" in
        --uninstall)
            remove_app
            ok "Lumo removed. Your settings and library remain in ~/.config/lumo."
            exit 0 ;;
        --purge)
            remove_app
            rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/lumo" "${XDG_CACHE_HOME:-$HOME/.cache}/lumo"
            ok "Lumo and all its local data have been removed."
            exit 0 ;;
        --version)
            shift
            [ $# -gt 0 ] || fail "--version requires a tag (e.g. v2.0.5)"
            REQ_TAG="$1" ;;
        -h|--help)
            sed -n '2,12p' "$0"
            exit 0 ;;
        *)
            fail "Unknown option: $1 (see --help)" ;;
    esac
    shift
done

if [ "$(id -u)" -eq 0 ] && [ -z "${LUMO_ALLOW_ROOT:-}" ]; then
    fail "Run this script as your normal user (without sudo). sudo will only be asked if system packages need to be installed."
fi

ARCH="$(uname -m)"
[ "$ARCH" = "x86_64" ] || fail "Prebuilt Linux packages are currently x86_64 only (detected: $ARCH)."

# --- 1. Runtime dependencies (CachyOS / Arch / others) -----------------------------------------
have_libmpv() {
    ldconfig -p 2>/dev/null | grep -q 'libmpv\.so\.2' && return 0
    for d in /usr/lib /usr/lib64 /usr/local/lib /usr/lib/x86_64-linux-gnu; do
        [ -e "$d/libmpv.so.2" ] && return 0
    done
    return 1
}

ensure_deps() {
    if command -v pacman >/dev/null 2>&1; then
        local missing=()
        local pkg
        for pkg in mpv fontconfig libxkbcommon hicolor-icon-theme curl tar; do
            pacman -Qi "$pkg" >/dev/null 2>&1 || missing+=("$pkg")
        done
        if [ "${#missing[@]}" -gt 0 ]; then
            info "Installing required packages via pacman: ${missing[*]}"
            sudo pacman -S --needed --noconfirm "${missing[@]}"
        fi
    else
        command -v curl >/dev/null 2>&1 || fail "curl is required. Install curl and re-run."
        command -v tar  >/dev/null 2>&1 || fail "tar is required. Install tar and re-run."
        if ! have_libmpv; then
            if command -v apt-get >/dev/null 2>&1; then
                info "Installing mpv / libmpv via apt"
                sudo apt-get update && sudo apt-get install -y mpv libmpv2 fontconfig libxkbcommon0 hicolor-icon-theme
            elif command -v dnf >/dev/null 2>&1; then
                info "Installing mpv via dnf"
                sudo dnf install -y mpv fontconfig libxkbcommon hicolor-icon-theme
            elif command -v zypper >/dev/null 2>&1; then
                info "Installing mpv via zypper"
                sudo zypper install -y mpv fontconfig libxkbcommon0 hicolor-icon-theme
            else
                fail "libmpv.so.2 (mpv) was not found. Install mpv using your package manager and re-run."
            fi
        fi
    fi
    have_libmpv || fail "libmpv.so.2 is still missing after installing mpv."
}

ensure_deps

# --- 2. Resolve release tarball URL from GitHub Releases ---------------------------------------
API_URL="https://api.github.com/repos/${REPO}/releases/latest"
if [ -n "$REQ_TAG" ]; then
    case "$REQ_TAG" in
        v*) ;;
        *) REQ_TAG="v$REQ_TAG" ;;
    esac
    API_URL="https://api.github.com/repos/${REPO}/releases/tags/${REQ_TAG}"
fi

info "Checking GitHub release (${REPO})..."
JSON="$(curl -fsSL -H 'Accept: application/vnd.github+json' "$API_URL")" \
    || fail "Could not reach GitHub API ($API_URL). Check your internet connection."

TAG="$(printf '%s\n' "$JSON" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
TAR_URL="$(printf '%s\n' "$JSON" | grep -oE 'https://[^"]+linux-x86_64\.tar\.gz' | head -n1 || true)"

[ -n "$TAR_URL" ] || fail "No prebuilt Linux package (linux-x86_64.tar.gz) found in release ${TAG:-latest}."

# --- 3. Download & extract ---------------------------------------------------------------------
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/lumo-install.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

ARCHIVE="$TMP_DIR/lumo-linux.tar.gz"
info "Downloading Lumo ${TAG}..."
curl -fL --progress-bar "$TAR_URL" -o "$ARCHIVE" \
    || fail "Download failed ($TAR_URL)."

info "Extracting package..."
tar -xzf "$ARCHIVE" -C "$TMP_DIR"

BUNDLE_DIR=""
if [ -f "$TMP_DIR/install.sh" ]; then
    BUNDLE_DIR="$TMP_DIR"
else
    for d in "$TMP_DIR"/*; do
        if [ -d "$d" ] && [ -f "$d/install.sh" ]; then
            BUNDLE_DIR="$d"
            break
        fi
    done
fi
[ -n "$BUNDLE_DIR" ] || fail "Downloaded archive is missing install.sh."

# --- 4. Run bundled installer (picks x86-64-v3 on CachyOS automatically) -----------------------
LUMO_BIN_DIR="$BIN_DIR" bash "$BUNDLE_DIR/install.sh"

# Ensure 'lumo' works directly from terminal even if ~/.local/bin isn't in PATH yet
if ! command -v lumo >/dev/null 2>&1 && [ -x "$BIN_DIR/lumo" ]; then
    if [ -w /usr/local/bin ]; then
        ln -sf "$BIN_DIR/lumo" /usr/local/bin/lumo
    fi
fi

ok "Lumo ${TAG} is installed and ready! Launch it from your app menu or run: $BIN_DIR/lumo"
