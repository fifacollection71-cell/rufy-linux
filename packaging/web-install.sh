#!/bin/sh
set -eu

# Universal Linux installer for Rufy Linux portable release tarballs.
# Usage:
#   curl -fsSL https://github.com/fifacollection71-cell/rufy-linux/releases/latest/download/web-install.sh | sudo sh

REPO="${RUFY_LINUX_REPO:-fifacollection71-cell/rufy-linux}"
VERSION="${RUFY_LINUX_VERSION:-}"

case "$REPO" in
    *"<USER>"*|""|*/*/*)
        echo "Error: RUFY_LINUX_REPO is not configured (got '$REPO')." >&2
        echo "Replace <USER> with your GitHub username or set RUFY_LINUX_REPO=owner/rufy-linux." >&2
        exit 1
        ;;
esac

if [ "$(id -u)" -ne 0 ]; then
    echo "Error: Run as root (for example: curl -fsSL ... | sudo sh)." >&2
    exit 1
fi

ARCH="$(uname -m)"
case "$ARCH" in
    x86_64|aarch64) ;;
    *)
        echo "Error: Unsupported architecture '$ARCH'. Supported: x86_64, aarch64." >&2
        exit 1
        ;;
esac

fetch_file() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url"
    else
        echo "Error: Neither curl nor wget is installed." >&2
        exit 1
    fi
}

resolve_latest_version() {
    latest_url="https://github.com/$REPO/releases/latest"
    if command -v curl >/dev/null 2>&1; then
        effective="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$latest_url")"
    elif command -v wget >/dev/null 2>&1; then
        effective="$(wget --max-redirect=5 --spider -S "$latest_url" 2>&1 | awk '/^  Location: /{loc=$2} END{print loc}' | tr -d '\r')"
    else
        echo "Error: Neither curl nor wget is installed." >&2
        exit 1
    fi
    tag="${effective##*/}"
    ver="${tag#v}"
    if [ -z "$ver" ] || [ "$ver" = "latest" ]; then
        echo "Error: Could not resolve latest release version from $latest_url." >&2
        exit 1
    fi
    printf '%s\n' "$ver"
}

install_runtime_deps() {
    [ "${RUFY_LINUX_SKIP_DEPS:-0}" = "1" ] && return 0
    if PATH="$PATH:/sbin:/usr/sbin" command -v mkfs.ext4 >/dev/null 2>&1 && \
       PATH="$PATH:/sbin:/usr/sbin" command -v mkfs.ntfs >/dev/null 2>&1; then
        return 0
    fi
    echo "Installing runtime formatting tools (e2fsprogs / NTFS)..."
    if command -v dnf >/dev/null 2>&1; then
        dnf install -y e2fsprogs ntfsprogs ntfs-3g || true
    elif command -v pacman >/dev/null 2>&1; then
        pacman -S --needed --noconfirm e2fsprogs ntfsprogs ntfs-3g || true
    elif command -v apt-get >/dev/null 2>&1; then
        apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y e2fsprogs ntfs-3g || true
    elif command -v zypper >/dev/null 2>&1; then
        zypper --non-interactive install e2fsprogs ntfsprogs ntfs-3g || true
    fi
}

if [ -z "$VERSION" ]; then
    VERSION="$(resolve_latest_version)"
fi
VERSION="${VERSION#v}"

ARCHIVE="rufy-linux-${VERSION}-linux-${ARCH}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/v${VERSION}"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

echo "Downloading ${ARCHIVE} (${REPO} v${VERSION})..."
fetch_file "${BASE_URL}/${ARCHIVE}" "${TMP_DIR}/${ARCHIVE}"
fetch_file "${BASE_URL}/${ARCHIVE}.sha256" "${TMP_DIR}/${ARCHIVE}.sha256"

echo "Verifying SHA-256 checksum..."
(cd "$TMP_DIR" && sha256sum -c "${ARCHIVE}.sha256")

install_runtime_deps

echo "Extracting and installing..."
tar -xzf "${TMP_DIR}/${ARCHIVE}" -C "$TMP_DIR"
BUNDLE_DIR="${TMP_DIR}/rufy-linux-${VERSION}-linux-${ARCH}"
"${BUNDLE_DIR}/install-tarball.sh"
if [ -f "${BUNDLE_DIR}/uninstall-tarball.sh" ]; then
    install -Dm755 "${BUNDLE_DIR}/uninstall-tarball.sh" /usr/share/rufy-linux/uninstall-tarball.sh
fi
