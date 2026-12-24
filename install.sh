#!/usr/bin/env bash
# Installs Simple Music Player for the current user (no root needed).
#
#   curl -fsSL https://raw.githubusercontent.com/Slaviaaa2/SimpleMusicPlayer/main/install.sh | bash
#
# Run from a source checkout it builds that checkout, run from an extracted
# release it installs the bundled binary. Otherwise it downloads the latest
# release and falls back to building the main branch.
set -euo pipefail

REPO_URL="https://github.com/Slaviaaa2/SimpleMusicPlayer"
RELEASE_ASSET="SimpleMusicPlayer-linux-x64.tar.gz"
APP_ID="io.github.slaviaaa2.SimpleMusicPlayer"
COMMAND_NAME="simple-music-player"
ICON_SIZES=(48 128 256 512)

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CACHE_HOME="${XDG_CACHE_HOME:-$HOME/.cache}"
BIN_PATH="$HOME/.local/bin/$COMMAND_NAME"
DESKTOP_PATH="$DATA_HOME/applications/$APP_ID.desktop"
SERVICE_MENU_PATH="$DATA_HOME/kio/servicemenus/$COMMAND_NAME.desktop"
APP_DATA_DIR="$DATA_HOME/SimpleMusicPlayer"
APP_CACHE_DIR="$CACHE_HOME/SimpleMusicPlayer"
TOOLS_DIR="$APP_DATA_DIR/tools"

WORK_DIR=""

usage() {
    cat <<EOF
Usage: install.sh [OPTIONS]

  --from-source   Build from source even if a release binary is available
  --no-tools      Do not download yt-dlp / Deno when they are missing
  --uninstall     Remove the app; playback history and cache are kept
  --purge         With --uninstall, also remove playback history and cache
  -h, --help      Show this help

With curl, pass options after "bash -s --":
  curl -fsSL .../install.sh | bash -s -- --uninstall
EOF
}

info() { printf '\033[1;34m::\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die() {
    printf '\033[1;31merror:\033[0m %s\n' "$*" >&2
    exit 1
}
has() { command -v "$1" >/dev/null 2>&1; }

cleanup() {
    if [[ -n "$WORK_DIR" ]]; then
        rm -rf -- "$WORK_DIR"
    fi
}

make_work_dir() {
    # Not /tmp: that is often a RAM disk, and a source build needs over 1 GB.
    mkdir -p "$CACHE_HOME"
    WORK_DIR="$(mktemp -d "$CACHE_HOME/simple-music-player-install.XXXXXX")"
}

download() { curl -fsSL --retry 3 -o "$2" "$1"; }

# verify FILE NAME CHECKSUMS: checks FILE against the entry for NAME.
verify() {
    local expected actual
    expected="$(awk -v name="$2" '$2 == name || $2 == "*" name { print $1 }' "$3")"
    actual="$(sha256sum "$1" | cut -d ' ' -f 1)"
    [[ -n "$expected" && "$expected" == "$actual" ]]
}

has_libvlc() {
    # Debian leaves /sbin out of a normal user's PATH.
    [[ "$(PATH="$PATH:/sbin:/usr/sbin" ldconfig -p 2>/dev/null)" == *libvlc.so.5* ]]
}

require_libvlc() {
    has_libvlc && return
    local hint="install VLC with your package manager"
    if has pacman; then
        hint="sudo pacman -S vlc vlc-plugins-all"
    elif has apt-get; then
        hint="sudo apt install vlc"
    elif has dnf; then
        hint="sudo dnf install vlc"
    elif has zypper; then
        hint="sudo zypper install vlc"
    fi
    die "libvlc was not found. Install it, then run this again: $hint"
}

build_from_source() {
    local tree="$1"
    has cargo || die "Building needs Rust. Install it from https://rustup.rs and run this again."
    if ! has pkg-config || ! pkg-config --exists libvlc; then
        die "Building needs pkg-config and the libvlc headers (Debian/Ubuntu: libvlc-dev, Fedora: vlc-devel, Arch: libvlc)."
    fi
    info "Building from source (this takes a few minutes)"
    cargo build --release --locked -p smp-app \
        --manifest-path "$tree/Cargo.toml" --target-dir "$tree/target"
}

# Prints nothing; succeeds if a usable release was extracted to $1.
fetch_release() {
    local destination="$1" archive="$WORK_DIR/$RELEASE_ASSET"
    local base="$REPO_URL/releases/latest/download"
    [[ "$(uname -m)" == x86_64 ]] || return 1
    download "$base/$RELEASE_ASSET" "$archive" 2>/dev/null || return 1
    download "$base/$RELEASE_ASSET.sha256" "$archive.sha256" || return 1
    verify "$archive" "$RELEASE_ASSET" "$archive.sha256" || die "The downloaded release is corrupt."
    mkdir -p "$destination"
    tar -xzf "$archive" -C "$destination" --strip-components=1
    # Fails when the binary needs a newer glibc than this system has.
    "$destination/SimpleMusicPlayer" --version >/dev/null 2>&1
}

fetch_source() {
    info "Downloading the source"
    mkdir -p "$1"
    download "$REPO_URL/archive/refs/heads/main.tar.gz" "$WORK_DIR/source.tar.gz"
    tar -xzf "$WORK_DIR/source.tar.gz" -C "$1" --strip-components=1
}

# Copies a .desktop file, pointing Exec at the installed binary. Desktop
# sessions do not necessarily have ~/.local/bin in PATH.
install_desktop_file() {
    local content
    content="$(<"$1")"
    mkdir -p "$(dirname "$2")"
    printf '%s\n' "${content//Exec=$COMMAND_NAME/"Exec=\"$BIN_PATH\""}" >"$2"
    chmod "$3" "$2"
}

install_files() {
    local binary="$1" packaging="$2" size
    info "Installing to $BIN_PATH"
    install -Dm755 "$binary" "$BIN_PATH"
    install_desktop_file "$packaging/$APP_ID.desktop" "$DESKTOP_PATH" 644
    # KDE only trusts service menus in the home directory if executable.
    install_desktop_file "$packaging/simple-music-player-servicemenu.desktop" "$SERVICE_MENU_PATH" 755
    for size in "${ICON_SIZES[@]}"; do
        install -Dm644 "$packaging/icons/$size.png" \
            "$DATA_HOME/icons/hicolor/${size}x$size/apps/$APP_ID.png"
    done
}

# Prints "TYPE DEFAULT_APP" for every type in the .desktop file $1.
default_apps() {
    has xdg-mime || return 0
    local type app
    while read -r type; do
        app="$(xdg-mime query default "$type" 2>/dev/null)" || true
        if [[ -n "$app" ]]; then
            printf '%s %s\n' "$type" "$app"
        fi
    done < <(sed -n 's/^MimeType=//p' "$1" | tr -s ';' '\n')
}

# Where nothing was chosen explicitly, a newly installed app can become the
# default by accident. $1 is the default_apps output from before.
restore_default_apps() {
    local type app
    while read -r type app; do
        if [[ -n "$app" && "$app" != "$APP_ID.desktop" &&
            "$(xdg-mime query default "$type" 2>/dev/null)" == "$APP_ID.desktop" ]]; then
            xdg-mime default "$app" "$type" 2>/dev/null || warn "Could not keep $app as the default for $type."
        fi
    done <<<"$1"
}

refresh_desktop_caches() {
    if has update-desktop-database; then
        update-desktop-database -q "$DATA_HOME/applications" || true
    fi
    if has gtk-update-icon-cache && [[ -f "$DATA_HOME/icons/hicolor/index.theme" ]]; then
        gtk-update-icon-cache -qtf "$DATA_HOME/icons/hicolor" || true
    fi
    if has kbuildsycoca6; then
        kbuildsycoca6 >/dev/null 2>&1 || true
    fi
}

# Apps started from the menu do not see what a shell profile adds to PATH
# (nvm, for example), so look where the desktop session looks.
desktop_has() {
    local session_path=""
    if has systemctl; then
        session_path="$(systemctl --user show-environment 2>/dev/null | sed -n 's/^PATH=//p')" || true
    fi
    [[ -x "$TOOLS_DIR/$1/$1" ]] || PATH="${session_path:-/usr/local/bin:/usr/bin:/bin}" command -v "$1" >/dev/null 2>&1
}

install_ytdlp() {
    local asset base="https://github.com/yt-dlp/yt-dlp/releases/latest/download"
    case "$(uname -m)" in
        x86_64) asset=yt-dlp_linux ;;
        aarch64) asset=yt-dlp_linux_aarch64 ;;
        *) return 1 ;;
    esac
    info "Downloading yt-dlp (for URL playback)"
    download "$base/$asset" "$WORK_DIR/$asset" || return 1
    download "$base/SHA2-256SUMS" "$WORK_DIR/yt-dlp.sums" || return 1
    verify "$WORK_DIR/$asset" "$asset" "$WORK_DIR/yt-dlp.sums" || return 1
    install -Dm755 "$WORK_DIR/$asset" "$TOOLS_DIR/yt-dlp/yt-dlp"
}

install_deno() {
    local asset base="https://github.com/denoland/deno/releases/latest/download"
    asset="deno-$(uname -m)-unknown-linux-gnu.zip"
    info "Downloading Deno (yt-dlp needs a JavaScript runtime for YouTube)"
    download "$base/$asset" "$WORK_DIR/$asset" || return 1
    download "$base/$asset.sha256sum" "$WORK_DIR/deno.sums" || return 1
    verify "$WORK_DIR/$asset" "$asset" "$WORK_DIR/deno.sums" || return 1
    mkdir -p "$WORK_DIR/deno"
    if has unzip; then
        unzip -qo "$WORK_DIR/$asset" -d "$WORK_DIR/deno" || return 1
    elif has bsdtar; then
        bsdtar -xf "$WORK_DIR/$asset" -C "$WORK_DIR/deno" || return 1
    elif has python3; then
        python3 -m zipfile -e "$WORK_DIR/$asset" "$WORK_DIR/deno" || return 1
    else
        return 1
    fi
    install -Dm755 "$WORK_DIR/deno/deno" "$TOOLS_DIR/deno/deno"
}

install_tools() {
    if ! desktop_has yt-dlp; then
        install_ytdlp || warn "yt-dlp could not be installed; URL playback will not work without it."
    fi
    if ! desktop_has deno && ! desktop_has node && ! desktop_has bun && ! desktop_has qjs; then
        install_deno || warn "Deno could not be installed; YouTube playback may fail."
    fi
    desktop_has ffmpeg || warn "ffmpeg was not found; install it to play mkv, webm and opus files."
}

uninstall() {
    local purge="$1" size
    rm -f -- "$BIN_PATH" "$DESKTOP_PATH" "$SERVICE_MENU_PATH"
    for size in "${ICON_SIZES[@]}"; do
        rm -f -- "$DATA_HOME/icons/hicolor/${size}x$size/apps/$APP_ID.png"
    done
    rm -rf -- "$TOOLS_DIR"
    if [[ "$purge" == true ]]; then
        rm -rf -- "$APP_DATA_DIR" "$APP_CACHE_DIR"
    fi
    refresh_desktop_caches
    info "Uninstalled."
    if [[ "$purge" != true ]]; then
        info "Playback history and cache were kept. Add --purge to remove them too."
    fi
}

main() {
    local from_source=false tools=true remove=false purge=false
    while (($#)); do
        case "$1" in
            --from-source) from_source=true ;;
            --no-tools) tools=false ;;
            --uninstall) remove=true ;;
            --purge) purge=true ;;
            -h | --help)
                usage
                return
                ;;
            *) die "Unknown option: $1 (see --help)" ;;
        esac
        shift
    done

    [[ "$(uname -s)" == Linux ]] || die "This installer is for Linux. See the README for other systems."
    if [[ "$remove" == true ]]; then
        uninstall "$purge"
        return
    fi
    [[ "$purge" == false ]] || die "--purge only works together with --uninstall."

    has curl || die "curl is required."
    require_libvlc
    trap cleanup EXIT
    make_work_dir

    # Empty when the script is piped into bash.
    local script="${BASH_SOURCE[0]:-}" tree=""
    if [[ -f "$script" ]]; then
        tree="$(cd "$(dirname "$script")" && pwd)"
    fi

    local binary=""
    if [[ "$from_source" == false && -n "$tree" && -x "$tree/SimpleMusicPlayer" ]]; then
        binary="$tree/SimpleMusicPlayer"
    elif [[ -z "$tree" || ! -f "$tree/crates/smp-app/Cargo.toml" ]]; then
        tree="$WORK_DIR/release"
        if [[ "$from_source" == false ]] && fetch_release "$tree"; then
            binary="$tree/SimpleMusicPlayer"
        else
            tree="$WORK_DIR/source"
            fetch_source "$tree"
        fi
    fi
    if [[ -z "$binary" ]]; then
        build_from_source "$tree"
        binary="$tree/target/release/SimpleMusicPlayer"
    fi

    local previous_defaults
    previous_defaults="$(default_apps "$tree/packaging/linux/$APP_ID.desktop")"
    install_files "$binary" "$tree/packaging/linux"
    if [[ "$tools" == true ]]; then
        install_tools
    fi
    refresh_desktop_caches
    restore_default_apps "$previous_defaults"

    info "Installed $("$BIN_PATH" --version)."
    info "Start it from the application menu, or run: $COMMAND_NAME"
    case ":$PATH:" in
        *":$HOME/.local/bin:"*) ;;
        *) warn "$HOME/.local/bin is not in PATH; the menu entry works, the command does not." ;;
    esac
}

main "$@"
