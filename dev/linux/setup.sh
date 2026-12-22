#!/usr/bin/env bash
# Haiku-Deck Linux/Steam Deck setup wizard.
#
# Currently sets up the optional MAKO Renderer frame-generation layer:
#   - MAKO is NOT bundled with Haiku (GPL-3.0-or-later layer; the default FG
#     model/runtime is CC BY-NC 4.0 with a non-commercial research/educational
#     use condition).
#   - When chosen (the default), this downloads the latest official MAKO
#     Renderer Linux archive from the MAKO project on GitHub and unpacks it
#     into the user's ~/.local prefix (or --prefix/FATES_MAKO_INSTALL_PREFIX).
#
# Usage:
#   setup.sh                 show the setup wizard (MAKO option checked by default)
#   setup.sh --mako-only     only offer/set up MAKO (used by launch-v12-mako.sh)
#   setup.sh --install-mako  install/update MAKO without asking
#   setup.sh --prefix DIR    install prefix (default: $HOME/.local)
#   setup.sh --help
set -euo pipefail

PREFIX="${FATES_MAKO_INSTALL_PREFIX:-$HOME/.local}"
MODE="wizard"

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix)
            if [ $# -lt 2 ]; then echo "setup.sh: --prefix needs a directory" >&2; exit 2; fi
            PREFIX="$2"
            shift 2
            ;;
        --prefix=*)
            PREFIX="${1#*=}"
            shift
            ;;
        --install-mako)
            MODE="install-mako"
            shift
            ;;
        --mako-only)
            MODE="mako-only"
            shift
            ;;
        --help|-h)
            sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "setup.sh: unknown option: $1 (try --help)" >&2
            exit 2
            ;;
    esac
done

MANIFEST="$PREFIX/share/mako-render/vulkan/implicit_layer.d/VkLayer_MAKO_render.json"
LIB="$PREFIX/lib/libmako-render.so"

have_mako() {
    [ -f "$MANIFEST" ] && [ -f "$LIB" ]
}

show_message() {
    local title="$1" text="$2"
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v zenity >/dev/null 2>&1; then
        zenity --info --title="$title" --text="$text" --width=520 >/dev/null 2>&1 || true
    elif [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v kdialog >/dev/null 2>&1; then
        kdialog --title "$title" --msgbox "$text" >/dev/null 2>&1 || true
    else
        printf '%s\n%s\n' "$title" "$text"
    fi
}

show_error() {
    local title="$1" text="$2"
    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v zenity >/dev/null 2>&1; then
        zenity --error --title="$title" --text="$text" --width=520 >/dev/null 2>&1 || true
    elif [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v kdialog >/dev/null 2>&1; then
        kdialog --title "$title" --error "$text" >/dev/null 2>&1 || true
    else
        printf '%s: %s\n' "$title" "$text" >&2
    fi
}

# Ask (default: checked/yes) whether to set up MAKO. Returns 0 to install.
ask_mako() {
    local text out=""
    text="Haiku-Deck setup

MAKO frame generation is optional and is NOT bundled with Haiku.
Checking it downloads the latest MAKO Renderer Linux archive from the MAKO
project on GitHub and installs it into $PREFIX.

MAKO's layer is GPL-3.0-or-later; its default frame-generation model and
runtime are CC BY-NC 4.0 (non-commercial, research/educational use).
You are responsible for how you use it."

    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v zenity >/dev/null 2>&1; then
        out=$(zenity --list --checklist \
            --title="Haiku-Deck setup" \
            --text="$text" \
            --column="On" --column="Component" \
            TRUE "MAKO frame generation" \
            --ok-label="Continue" --cancel-label="Skip" \
            --width=640 --height=360 2>/dev/null) || return 1
        case "$out" in
            *"MAKO frame generation"*|*TRUE*) return 0 ;;
            *) return 1 ;;
        esac
    fi

    if [ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] && command -v kdialog >/dev/null 2>&1; then
        out=$(kdialog --title "Haiku-Deck setup" \
            --checklist "$text" \
            "mako" "MAKO frame generation" on \
            --ok-label "Continue" --cancel-label "Skip" 2>/dev/null) || return 1
        case "$out" in
            *mako*|*MAKO*) return 0 ;;
            *) return 1 ;;
        esac
    fi

    if [ -t 0 ]; then
        printf '\n%s\n\nSet up MAKO frame generation? [Y/n] ' "$text"
        if read -r out; then
            case "$out" in
                [nN]*) return 1 ;;
                *) return 0 ;;
            esac
        fi
    fi
    return 1
}

fetch_latest_release() {
    local json="$1"
    python3 - "$json" <<'PY' 2>/dev/null || true
import json, sys
try:
    releases = json.load(open(sys.argv[1]))
except Exception:
    sys.exit(1)
for release in releases:
    tag = release.get("tag_name") or ""
    if not tag.startswith("render-v") or release.get("draft"):
        continue
    for asset in release.get("assets") or []:
        name = asset.get("name") or ""
        if name.startswith("MAKO-Renderer") and name.endswith("-linux.tar.xz"):
            print(f"{tag}|{name}|{asset.get('browser_download_url', '')}")
            sys.exit(0)
sys.exit(1)
PY
}

install_mako() {
    if have_mako; then
        local ver=""
        ver=$(cat "$PREFIX/MAKO-Renderer-version.txt" 2>/dev/null || true)
        show_message "Haiku-Deck setup" "MAKO Renderer is already installed in $PREFIX${ver:+ (v$ver)}.

Use ./launch-v12-mako.sh (or launch.sh) to play with it.
Set FATES_MAKO=0 to turn it off."
        return 0
    fi

    local tmp tag="" asset="" url="" info=""
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/haiku-mako.XXXXXX") || {
        show_error "Haiku-Deck setup" "Could not create a temporary folder."
        return 1
    }
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" RETURN

    if command -v curl >/dev/null 2>&1 && curl -fsSL --max-time 30 \
        -H "User-Agent: Haiku-Deck-setup" \
        -H "Accept: application/vnd.github+json" \
        "https://api.github.com/repos/eugeniosegala/MAKO/releases?per_page=30" \
        -o "$tmp/releases.json" 2>/dev/null; then
        info=$(fetch_latest_release "$tmp/releases.json" || true)
    fi
    if [ -n "$info" ]; then
        IFS='|' read -r tag asset url <<<"$info"
    fi
    if [ -z "$url" ]; then
        # Fallback to the current known Renderer release when the GitHub API
        # is unavailable or rate-limited.
        tag="render-v5.9.0"
        asset="MAKO-Renderer-v5.9.0-linux.tar.xz"
        url="https://github.com/eugeniosegala/MAKO/releases/download/render-v5.9.0/MAKO-Renderer-v5.9.0-linux.tar.xz"
    fi

    printf 'Haiku-Deck setup: downloading MAKO Renderer %s (%s)...\n' "$tag" "$asset"
    if ! command -v curl >/dev/null 2>&1; then
        show_error "Haiku-Deck setup" "curl is required to download MAKO Renderer."
        return 1
    fi
    if ! curl -fL --retry 2 --connect-timeout 20 --max-time 300 -o "$tmp/$asset" "$url"; then
        show_error "Haiku-Deck setup" "Could not download MAKO Renderer ($tag). Check your internet connection and try again."
        return 1
    fi
    mkdir -p "$PREFIX"
    printf 'Haiku-Deck setup: installing into %s...\n' "$PREFIX"
    if ! tar -xJf "$tmp/$asset" -C "$PREFIX" --no-same-owner; then
        show_error "Haiku-Deck setup" "Could not unpack the MAKO Renderer archive into $PREFIX."
        return 1
    fi
    if ! have_mako; then
        show_error "Haiku-Deck setup" "MAKO Renderer was unpacked, but VkLayer_MAKO_render.json was not found under $PREFIX/share/mako-render/vulkan/implicit_layer.d."
        return 1
    fi
    show_message "Haiku-Deck setup" "MAKO Renderer $tag installed into $PREFIX.

Launch with ./launch-v12-mako.sh (fps overlay), or ./launch.sh (MAKO is
enabled by default once installed; set FATES_MAKO=0 to turn it off).

MAKO is not part of Haiku; keep its license/notices and follow its terms."
    return 0
}

case "$MODE" in
    install-mako)
        install_mako
        ;;
    mako-only)
        if have_mako; then
            exit 0
        fi
        if ask_mako; then
            install_mako
        else
            exit 1
        fi
        ;;
    wizard)
        if have_mako; then
            install_mako
        elif ask_mako; then
            install_mako
        fi
        ;;
esac
