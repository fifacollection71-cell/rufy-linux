#!/usr/bin/env python3
"""
Exports the current verified rufy-linux project (Cargo.toml, src/*, vm/*) into
exports/rufy-linux-v<version>-bundle.{md,txt}, reading the version from Cargo.toml.
"""

import re
from pathlib import Path

LANG_MAP = {
    ".rs": "rust",
    ".toml": "toml",
    ".py": "python",
    ".sh": "bash",
    ".md": "markdown",
    ".policy": "xml",
    ".conf": "xml",
    ".service": "ini",
    ".desktop": "ini",
    ".svg": "xml",
    ".spec": "spec",
    ".aur": "bash",
}


def read_cargo_version(cargo_toml: Path) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    m = re.search(r'^version\s*=\s*"([^"]+)"', text, flags=re.MULTILINE)
    if not m:
        raise ValueError(f"Could not parse package version from {cargo_toml}")
    return m.group(1)


def collect_project_files(root: Path) -> list[Path]:
    files = [root / "Cargo.toml"]
    if (root / "build.rs").is_file():
        files.append(root / "build.rs")
    if (root / "Makefile").is_file():
        files.append(root / "Makefile")
    for doc_name in ("README.md", "CHANGELOG.md", "DBUS_API.md", "THIRD_PARTY.md"):
        doc_path = root / doc_name
        if doc_path.is_file():
            files.append(doc_path)
    files.extend(sorted((root / "src").glob("*.rs")))
    gui_dir = root / "src" / "gui"
    if gui_dir.is_dir():
        files.extend(sorted(gui_dir.glob("*.rs")))
    bin_dir = root / "src" / "bin"
    if bin_dir.is_dir():
        files.extend(sorted(bin_dir.glob("*.rs")))
    pkg_dir = root / "packaging"
    if pkg_dir.is_dir():
        for p in sorted(pkg_dir.iterdir()):
            if p.is_file() and (
                p.name in {"PKGBUILD", "Containerfile.portable"}
                or p.suffix in {".policy", ".conf", ".service", ".desktop", ".svg", ".sh", ".spec", ".aur"}
            ):
                files.append(p)
    for p in sorted((root / "vm").iterdir()):
        if p.is_file() and p.suffix in {".md", ".sh", ".py"} and p.name != "export_bundle.py":
            files.append(p)
    export_self = root / "vm" / "export_bundle.py"
    if export_self.exists():
        files.append(export_self)
    return files


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    exports = root / "exports"
    exports.mkdir(parents=True, exist_ok=True)

    version = read_cargo_version(root / "Cargo.toml")
    files = collect_project_files(root)

    md_parts = [
        f"# rufy-linux (v{version} + Verified Fixes & Persistent KVM USB-Emulated VM Harness)\n",
        "## Build, Test & VM Commands\n",
        "```bash\n"
        "sudo pacman -S --needed rust qemu-base edk2-ovmf pkgconf systemd-libs mtools dosfstools ntfs-3g\n"
        f"cd {root}\n"
        "cargo test\n"
        "cargo build --release\n"
        "./vm/run_vm_suite.sh\n"
        "```\n",
    ]

    txt_parts = [
        f"rufy-linux (v{version} + Verified Fixes & Persistent KVM USB-Emulated VM Harness)\n",
        "=" * 72 + "\n\n",
        "BUILD, TEST & VM COMMANDS:\n",
        "  sudo pacman -S --needed rust qemu-base edk2-ovmf pkgconf systemd-libs mtools dosfstools ntfs-3g\n",
        f"  cd {root}\n",
        "  cargo test && cargo build --release\n",
        "  ./vm/run_vm_suite.sh\n\n",
    ]

    for path in files:
        rel = path.relative_to(root)
        lang = (
            "bash"
            if path.name == "PKGBUILD"
            else "makefile"
            if path.name == "Makefile"
            else "dockerfile"
            if path.name == "Containerfile.portable"
            else LANG_MAP.get(path.suffix, "text")
        )
        content = path.read_text(encoding="utf-8").rstrip()
        md_parts.append(f"\n## `{rel}`\n\n```{lang}\n{content}\n```\n")
        txt_parts.append(f"\n{'=' * 72}\nFILE: {rel}\n{'=' * 72}\n{content}\n")

    md_out = exports / f"rufy-linux-v{version}-bundle.md"
    txt_out = exports / f"rufy-linux-v{version}-bundle.txt"
    md_out.write_text("".join(md_parts), encoding="utf-8")
    txt_out.write_text("".join(txt_parts), encoding="utf-8")

    print(f"Exported v{version}:")
    print(f"  {md_out}")
    print(f"  {txt_out}")


if __name__ == "__main__":
    main()
