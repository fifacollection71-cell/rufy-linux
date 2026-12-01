#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJ_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$PROJ_DIR/dist"

MODE="auto"   # auto | container | local
ENGINE=""     # podman | docker
CARGO_FEATURES="gui"
SKIP_ISA=0

usage() {
    cat << 'EOF'
Usage: ./packaging/build-portable-tarball.sh [OPTIONS]

Builds a portable baseline-CPU Linux release tarball (.tar.gz + .sha256)
containing binaries, systemd/D-Bus/Polkit units, icons, completions, man pages,
and self-contained install/uninstall scripts.

Options:
  --container       Build inside Debian 12 (glibc 2.36) via podman/docker (recommended)
  --local           Build directly on the host with baseline x86-64/generic CPU flags
  --engine <BIN>    Container engine to use (podman or docker)
  --headless        Build CLI + daemon only (omit rufy-linux-gui)
  --skip-isa        Skip objdump baseline-ISA check
  -h, --help        Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --container) MODE="container" ;;
        --local) MODE="local" ;;
        --engine) ENGINE="${2:?Missing value for --engine}"; shift ;;
        --headless) CARGO_FEATURES="" ;;
        --skip-isa) SKIP_ISA=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unknown option: $1" >&2; usage >&2; exit 1 ;;
    esac
    shift
done

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$PROJ_DIR/Cargo.toml" | head -n1)"
ARCH="$(uname -m)"
SUFFIX=""
[[ -z "$CARGO_FEATURES" ]] && SUFFIX="-headless"
ARCHIVE_BASE="rufy-linux-${VERSION}-linux-${ARCH}${SUFFIX}"
mkdir -p "$DIST_DIR"

if [[ "$MODE" == "auto" ]]; then
    if command -v podman >/dev/null 2>&1 || command -v docker >/dev/null 2>&1; then
        MODE="container"
    else
        echo "Note: Neither podman nor docker found; falling back to --local host build." >&2
        MODE="local"
    fi
fi

stage_and_pack() {
    local stage_root="$1"
    local bundle_dir="$stage_root/$ARCHIVE_BASE"
    local payload_dir="$bundle_dir/payload"
    local target_dir="$2"

    mkdir -p "$payload_dir"
    make -C "$PROJ_DIR" install \
        PREFIX=/usr \
        DESTDIR="$payload_dir" \
        TARGET_DIR="$target_dir"

    # Record exact installed file manifest for clean uninstall
    (cd "$payload_dir" && find . -type f -o -type l | sed 's|^\./|/|' | sort) \
        > "$bundle_dir/MANIFEST.txt"

    for doc in README.md LICENSE THIRD_PARTY.md CHANGELOG.md; do
        [[ -f "$PROJ_DIR/$doc" ]] && cp "$PROJ_DIR/$doc" "$bundle_dir/$doc"
    done

    cat > "$bundle_dir/install-tarball.sh" << 'INST_EOF'
#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ "$(id -u)" -ne 0 ]]; then
    exec sudo -- "$0" "$@"
fi

cp -r --preserve=mode,links --no-preserve=ownership,context,xattr "$DIR/payload/usr/." /usr/
install -Dm644 "$DIR/MANIFEST.txt" /usr/share/rufy-linux/MANIFEST.txt
[[ -f "$DIR/uninstall-tarball.sh" ]] && install -Dm755 "$DIR/uninstall-tarball.sh" /usr/share/rufy-linux/uninstall-tarball.sh

if command -v restorecon >/dev/null 2>&1; then
    restorecon -RF \
        /usr/bin/rufy-linux \
        /usr/bin/rufy-linuxd \
        /usr/bin/rufy-linux-gui \
        /usr/lib/systemd/system/rufy-linuxd.service \
        /usr/share/dbus-1 \
        /usr/share/polkit-1 \
        /usr/share/rufy-linux \
        /usr/share/applications \
        /usr/share/icons/hicolor \
        /usr/share/licenses/rufy-linux \
        /usr/share/doc/rufy-linux \
        /usr/share/man \
        /usr/share/bash-completion \
        /usr/share/zsh \
        /usr/share/fish 2>/dev/null || true
fi

systemctl daemon-reload 2>/dev/null || true
systemctl reload dbus-broker.service 2>/dev/null || systemctl reload dbus.service 2>/dev/null || true
systemctl try-restart polkit.service 2>/dev/null || true
gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database -q /usr/share/applications 2>/dev/null || true

MISSING=()
command -v mkfs.ext4 >/dev/null 2>&1 || MISSING+=("e2fsprogs (mkfs.ext4 for --persistence)")
command -v mkfs.ntfs >/dev/null 2>&1 || MISSING+=("ntfsprogs on Fedora & Arch / ntfs-3g on Debian & Ubuntu (mkfs.ntfs for --windows)")
if [[ ${#MISSING[@]} -gt 0 ]]; then
    echo ""
    echo "Optional runtime tools not currently installed:"
    for m in "${MISSING[@]}"; do echo "  - $m"; done
fi

if ! pgrep -af 'polkit-.*agent|xfce-polkit|lxqt-policykit' >/dev/null 2>&1; then
    echo ""
    echo "Note: No active graphical Polkit authentication agent detected."
    echo "Ensure a Polkit agent (e.g. polkit-kde-agent or polkit-gnome) runs in your desktop session."
fi

echo ""
echo "Installed rufy-linux successfully."
echo "  GUI : rufy-linux-gui  (or rufy-linux-gui --software-render on older GPUs)"
echo "  CLI : rufy-linux --help"
INST_EOF
    chmod 755 "$bundle_dir/install-tarball.sh"

    cat > "$bundle_dir/uninstall-tarball.sh" << 'UNINST_EOF'
#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ "$(id -u)" -ne 0 ]]; then
    exec sudo -- "$0" "$@"
fi

MANIFEST="/usr/share/rufy-linux/MANIFEST.txt"
[[ -f "$MANIFEST" ]] || MANIFEST="$DIR/MANIFEST.txt"
if [[ ! -f "$MANIFEST" ]]; then
    echo "MANIFEST.txt not found; aborting uninstall." >&2
    exit 1
fi

while IFS= read -r path; do
    [[ -n "$path" && "$path" == /usr/* ]] && rm -f "$path"
done < "$MANIFEST"
rm -rf /usr/share/rufy-linux /usr/share/licenses/rufy-linux /usr/share/doc/rufy-linux

systemctl daemon-reload 2>/dev/null || true
systemctl reload dbus-broker.service 2>/dev/null || systemctl reload dbus.service 2>/dev/null || true
gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database -q /usr/share/applications 2>/dev/null || true
echo "Uninstalled rufy-linux."
UNINST_EOF
    chmod 755 "$bundle_dir/uninstall-tarball.sh"

    # Report maximum GLIBC version required by built binaries
    if command -v objdump >/dev/null 2>&1; then
        echo "=== Maximum GLIBC symbol versions ==="
        for b in "$target_dir"/rufy-linux "$target_dir"/rufy-linuxd "$target_dir"/rufy-linux-gui; do
            [[ -x "$b" ]] || continue
            max_glibc="$(objdump -T "$b" 2>/dev/null | grep -oE 'GLIBC_[0-9]+\.[0-9]+' | sort -Vu | tail -n1 || true)"
            echo "  $(basename "$b"): ${max_glibc:-unknown}"
        done
    fi

    local out_tar="$DIST_DIR/${ARCHIVE_BASE}.tar.gz"
    tar -C "$stage_root" -czf "$out_tar" "$ARCHIVE_BASE"
    (cd "$DIST_DIR" && sha256sum "${ARCHIVE_BASE}.tar.gz" > "${ARCHIVE_BASE}.tar.gz.sha256")
    echo "=== Built portable archive ==="
    ls -lh "$out_tar" "${out_tar}.sha256"
    cat "${out_tar}.sha256"
}

if [[ "$MODE" == "local" ]]; then
    STAGE_TMP="$(mktemp -d)"
    trap 'rm -rf "$STAGE_TMP"' EXIT
    LOCAL_TARGET="$STAGE_TMP/target"
    echo "=== Building portable baseline binaries locally (host glibc) ==="
    CARGO_TARGET_DIR="$LOCAL_TARGET" make -C "$PROJ_DIR" build-portable \
        CARGO_FEATURES="$CARGO_FEATURES" \
        TARGET_DIR="$LOCAL_TARGET/release"
    if [[ "$SKIP_ISA" -eq 0 ]]; then
        make -C "$PROJ_DIR" check-isa TARGET_DIR="$LOCAL_TARGET/release"
    fi
    stage_and_pack "$STAGE_TMP" "$LOCAL_TARGET/release"
    exit 0
fi

# Containerized Debian 12 (glibc 2.36) build
if [[ -z "$ENGINE" ]]; then
    if command -v podman >/dev/null 2>&1; then
        ENGINE="podman"
    elif command -v docker >/dev/null 2>&1; then
        ENGINE="docker"
    else
        echo "Container engine (podman or docker) not found. Install podman/docker or pass --local." >&2
        exit 1
    fi
fi

IMAGE_TAG="rufy-linux-portable-builder:bookworm"
echo "=== Building Debian 12 (glibc 2.36) builder image via $ENGINE ==="
"$ENGINE" build -t "$IMAGE_TAG" -f "$SCRIPT_DIR/Containerfile.portable" "$PROJ_DIR"

echo "=== Compiling portable baseline binaries inside $IMAGE_TAG ==="
"$ENGINE" run --rm \
    -v "$PROJ_DIR:/src:ro" \
    -v "$DIST_DIR:/out:rw" \
    -e "CARGO_FEATURES=$CARGO_FEATURES" \
    -e "SKIP_ISA=$SKIP_ISA" \
    "$IMAGE_TAG" \
    bash -euo pipefail -c '
        cp -a /src /tmp/buildsrc
        cd /tmp/buildsrc
        export CARGO_TARGET_DIR=/tmp/cargo-target
        make build-portable CARGO_FEATURES="$CARGO_FEATURES" TARGET_DIR="$CARGO_TARGET_DIR/release"
        if [ "$SKIP_ISA" -eq 0 ]; then
            make check-isa TARGET_DIR="$CARGO_TARGET_DIR/release"
        fi
        # Repack using the same script in local mode pointing at /out
        STAGE=/tmp/stage
        mkdir -p "$STAGE"
        DIST_OVERRIDE=/out
        VERSION="$(sed -n '\''s/^version = "\(.*\)"/\1/p'\'' Cargo.toml | head -n1)"
        ARCH="$(uname -m)"
        SUFFIX=""
        [ -z "$CARGO_FEATURES" ] && SUFFIX="-headless"
        ARCHIVE_BASE="rufy-linux-${VERSION}-linux-${ARCH}${SUFFIX}"
        BUNDLE="$STAGE/$ARCHIVE_BASE"
        mkdir -p "$BUNDLE/payload"
        make install PREFIX=/usr DESTDIR="$BUNDLE/payload" TARGET_DIR="$CARGO_TARGET_DIR/release"
        (cd "$BUNDLE/payload" && find . -type f -o -type l | sed '\''s|^\./|/|'\'' | sort) > "$BUNDLE/MANIFEST.txt"
        for doc in README.md LICENSE THIRD_PARTY.md CHANGELOG.md; do
            [ -f "$doc" ] && cp "$doc" "$BUNDLE/$doc"
        done
        sed -n "/^    cat > \"\$bundle_dir\/install-tarball.sh\"/,/^INST_EOF$/p" packaging/build-portable-tarball.sh \
            | sed "1d;\$d" > "$BUNDLE/install-tarball.sh"
        sed -n "/^    cat > \"\$bundle_dir\/uninstall-tarball.sh\"/,/^UNINST_EOF$/p" packaging/build-portable-tarball.sh \
            | sed "1d;\$d" > "$BUNDLE/uninstall-tarball.sh"
        chmod 755 "$BUNDLE/install-tarball.sh" "$BUNDLE/uninstall-tarball.sh"
        echo "=== Maximum GLIBC symbol versions (Debian 12 container) ==="
        for b in "$CARGO_TARGET_DIR"/release/rufy-linux "$CARGO_TARGET_DIR"/release/rufy-linuxd "$CARGO_TARGET_DIR"/release/rufy-linux-gui; do
            [ -x "$b" ] || continue
            max_glibc="$(objdump -T "$b" 2>/dev/null | grep -oE "GLIBC_[0-9]+\.[0-9]+" | sort -Vu | tail -n1 || true)"
            echo "  $(basename "$b"): ${max_glibc:-unknown}"
        done
        tar -C "$STAGE" -czf "/out/${ARCHIVE_BASE}.tar.gz" "$ARCHIVE_BASE"
        (cd /out && sha256sum "${ARCHIVE_BASE}.tar.gz" > "${ARCHIVE_BASE}.tar.gz.sha256")
    '

echo "=== Portable Debian 12 (glibc 2.36) release archive ready ==="
ls -lh "$DIST_DIR/${ARCHIVE_BASE}.tar.gz" "$DIST_DIR/${ARCHIVE_BASE}.tar.gz.sha256"
cat "$DIST_DIR/${ARCHIVE_BASE}.tar.gz.sha256"
