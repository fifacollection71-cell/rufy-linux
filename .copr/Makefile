# Fedora Copr custom SRPM builder (used automatically by Copr's make_srpm method).
# Generates both the clean source tarball and offline cargo vendor tarball
# so Fedora Copr chroots can build completely offline.

SHELL := /bin/bash

outdir ?= .
spec ?= packaging/rufy-linux.spec

.PHONY: srpm
srpm:
	@set -euo pipefail; \
	if [ "$$(id -u)" -eq 0 ] && command -v dnf >/dev/null 2>&1; then \
		missing=""; \
		command -v cargo >/dev/null 2>&1 || missing="$$missing cargo rust"; \
		command -v rpmbuild >/dev/null 2>&1 || missing="$$missing rpm-build"; \
		command -v tar >/dev/null 2>&1 || missing="$$missing tar"; \
		command -v gzip >/dev/null 2>&1 || missing="$$missing gzip"; \
		[ -z "$$missing" ] || dnf -y install $$missing; \
	fi; \
	mkdir -p "$(outdir)"; \
	outdir_abs="$$(cd "$(outdir)" && pwd)"; \
	version="$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"; \
	work="$$(mktemp -d)"; \
	trap 'rm -rf "$$work"' EXIT; \
	src_dir="$$work/rufy-linux-$$version"; \
	mkdir -p "$$src_dir" "$$work/SOURCES"; \
	tar -cf - \
		--exclude=.git \
		--exclude=target \
		--exclude=dist \
		--exclude=exports \
		--exclude=vm/cache \
		--exclude=vm/disks \
		--exclude=vm/logs \
		--exclude='vm/share*' \
		--exclude='packaging/src' \
		--exclude='packaging/pkg' \
		--exclude='packaging/*.pkg.tar.zst' \
		--exclude='packaging/*.tar.gz' \
		. | tar -xf - -C "$$src_dir"; \
	tar -C "$$work" -czf "$$work/SOURCES/rufy-linux-$$version.tar.gz" "rufy-linux-$$version"; \
	(cd "$$src_dir" && cargo vendor --locked vendor >/dev/null); \
	tar -C "$$src_dir" -czf "$$work/SOURCES/rufy-linux-$$version-vendor.tar.gz" vendor; \
	cp "$(spec)" "$$work/rufy-linux.spec"; \
	rpmbuild -bs \
		--define "_sourcedir $$work/SOURCES" \
		--define "_srcrpmdir $$outdir_abs" \
		"$$work/rufy-linux.spec"
