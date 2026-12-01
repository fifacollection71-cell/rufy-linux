#!/usr/bin/env bash
set -euo pipefail

PKG_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$PKG_DIR"

PKGVER="$(sed -n 's/^pkgver=//p' PKGBUILD | head -n1)"
PKGREL="$(sed -n 's/^pkgrel=//p' PKGBUILD | head -n1)"
ARCH="$(uname -m)"
PKG_FILE="rufy-linux-${PKGVER}-${PKGREL}-${ARCH}.pkg.tar.zst"

REBUILD=0
PORTABLE=0
for arg in "$@"; do
    case "$arg" in
        --rebuild) REBUILD=1 ;;
        --portable) PORTABLE=1; REBUILD=1 ;;
        -h|--help)
            echo "Usage: $0 [--rebuild] [--portable]"
            echo "  --rebuild   Force fresh makepkg -sfc build before installing"
            echo "  --portable  Build with baseline x86-64/generic CPU flags for older PCs"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

if [[ "$REBUILD" -eq 1 || ! -f "$PKG_FILE" ]]; then
    echo "=== Building ${PKG_FILE} with makepkg -sfc (portable=${PORTABLE}) ==="
    RUFY_LINUX_PORTABLE="$PORTABLE" makepkg -sfc
fi

if [[ ! -f "$PKG_FILE" ]]; then
    echo "Failed to locate built ${PKG_FILE} in $PKG_DIR" >&2
    exit 1
fi

echo "=== Installing ${PKG_FILE} (pacman hooks reload systemd/D-Bus automatically) ==="
sudo pacman -U "${PKG_FILE}"

if ! pgrep -af 'polkit-.*agent|xfce-polkit|lxqt-policykit' >/dev/null 2>&1; then
    echo ""
    echo "Note: No active graphical Polkit authentication agent detected in this session."
    if [[ "${XDG_CURRENT_DESKTOP:-}" == "niri" ]] && [[ -x /usr/lib/polkit-kde-authentication-agent-1 ]]; then
        echo "On Niri, add this line to ~/.config/niri/config.kdl once so password dialogs appear automatically:"
        echo '  spawn-at-startup "/usr/lib/polkit-kde-authentication-agent-1"'
    else
        echo "Ensure a Polkit agent (e.g. polkit-kde-agent) is running before using rufy-linux-gui."
    fi
fi

echo "Done! Launch 'rufy-linux-gui' from your app launcher or run 'rufy-linux --help'."
