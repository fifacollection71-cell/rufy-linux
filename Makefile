PREFIX ?= /usr
DESTDIR ?=
CARGO ?= cargo
CARGO_FEATURES ?= gui
PORTABLE ?= 0

BINDIR := $(PREFIX)/bin
DATADIR := $(PREFIX)/share
MANDIR := $(DATADIR)/man
SYSTEMD_UNIT_DIR := $(PREFIX)/lib/systemd/system
DBUS_CONF_DIR := $(DATADIR)/dbus-1/system.d
DBUS_SVC_DIR := $(DATADIR)/dbus-1/system-services
POLKIT_ACTION_DIR := $(DATADIR)/polkit-1/actions

TARGET_DIR ?= target/release
CLI_BIN := $(TARGET_DIR)/rufy-linux
DAEMON_BIN := $(TARGET_DIR)/rufy-linuxd
GUI_BIN := $(TARGET_DIR)/rufy-linux-gui

UNAME_M := $(shell uname -m)
ifeq ($(UNAME_M),x86_64)
PORTABLE_RUSTFLAGS := -C target-cpu=x86-64
else
PORTABLE_RUSTFLAGS := -C target-cpu=generic
endif

FEATURE_FLAG := $(if $(strip $(CARGO_FEATURES)),--features "$(CARGO_FEATURES)",)

.PHONY: all build build-portable check-isa test install uninstall clean

all: build

build:
ifeq ($(PORTABLE),1)
	RUSTFLAGS="$(PORTABLE_RUSTFLAGS)" $(CARGO) build --release --locked $(FEATURE_FLAG)
else
	$(CARGO) build --release --locked $(FEATURE_FLAG)
endif

build-portable:
	$(MAKE) build PORTABLE=1

define CHECK_ISA_PY
import os, re, subprocess, sys

sym_re = re.compile(r"^[0-9a-f]+\s+<(.+)>:")
insn_re = re.compile(r"ymm[0-9]|zmm[0-9]|\b(vmov|vpxor|vpadd|vpbroadcast|vfmadd|mulx|pdep|pext|bzhi|shlx|shrx|sarx|rorx|andn)\b")
disp_re = re.compile(r"(avx2|avx512|bmi2|fma|sha_ni|_avx\b|HUF_decompress4X[12]_usingDTable_internal_fast)")

for bin_path in sys.argv[1:]:
    if not (os.path.isfile(bin_path) and os.access(bin_path, os.X_OK)):
        continue
    proc = subprocess.Popen(["objdump", "-d", "-C", bin_path], stdout=subprocess.PIPE, text=True)
    cur = "<unknown>"
    dispatched = set()
    bad = {}
    for line in proc.stdout:
        m = sym_re.match(line)
        if m:
            cur = m.group(1)
            continue
        if insn_re.search(line):
            if disp_re.search(cur):
                dispatched.add(cur)
            else:
                bad[cur] = bad.get(cur, 0) + 1
    rc = proc.wait()
    if rc != 0:
        sys.exit(rc)
    if bad:
        print(f"FAIL: non-baseline x86-64 instructions detected in {bin_path}:")
        for sym, count in sorted(bad.items(), key=lambda kv: -kv[1])[:20]:
            print(f"  {count:6d}  {sym}")
        sys.exit(1)
    print(f"PASS: {bin_path} uses baseline x86-64 instructions only (skipped {len(dispatched)} runtime-dispatched SIMD/BMI2 helpers)")
endef
export CHECK_ISA_PY

check-isa:
	@if [ "$(UNAME_M)" = "x86_64" ]; then \
		command -v objdump >/dev/null || { echo "objdump not found (install binutils)"; exit 1; }; \
		command -v python3 >/dev/null || { echo "python3 not found"; exit 1; }; \
		python3 -c "$$CHECK_ISA_PY" "$(CLI_BIN)" "$(DAEMON_BIN)" "$(GUI_BIN)"; \
	else \
		echo "Skipping x86-64 ISA check on $(UNAME_M)"; \
	fi

test:
	$(CARGO) test --all-features

install:
	@test -x "$(CLI_BIN)" && test -x "$(DAEMON_BIN)" || { echo "Run 'make build' (or 'make build-portable') first."; exit 1; }
	install -Dm755 "$(CLI_BIN)" "$(DESTDIR)$(BINDIR)/rufy-linux"
	install -Dm755 "$(DAEMON_BIN)" "$(DESTDIR)$(BINDIR)/rufy-linuxd"
	@if [ -x "$(GUI_BIN)" ]; then \
		install -Dm755 "$(GUI_BIN)" "$(DESTDIR)$(BINDIR)/rufy-linux-gui"; \
		install -dm755 "$(DESTDIR)$(DATADIR)/applications"; \
		sed "s|/usr/bin|$(BINDIR)|g" packaging/rufy-linux.desktop > "$(DESTDIR)$(DATADIR)/applications/rufy-linux.desktop"; \
		chmod 644 "$(DESTDIR)$(DATADIR)/applications/rufy-linux.desktop"; \
		install -Dm644 packaging/rufy-linux.svg "$(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/rufy-linux.svg"; \
	fi
	install -dm755 "$(DESTDIR)$(SYSTEMD_UNIT_DIR)"
	sed "s|/usr/bin|$(BINDIR)|g" packaging/rufy-linuxd.service > "$(DESTDIR)$(SYSTEMD_UNIT_DIR)/rufy-linuxd.service"; \
	chmod 644 "$(DESTDIR)$(SYSTEMD_UNIT_DIR)/rufy-linuxd.service"
	install -Dm644 packaging/io.github.rufylinux.Daemon1.conf "$(DESTDIR)$(DBUS_CONF_DIR)/io.github.rufylinux.Daemon1.conf"
	install -Dm644 packaging/io.github.rufylinux.Daemon1.service "$(DESTDIR)$(DBUS_SVC_DIR)/io.github.rufylinux.Daemon1.service"
	install -Dm644 packaging/io.github.rufylinux.policy "$(DESTDIR)$(POLKIT_ACTION_DIR)/io.github.rufylinux.policy"
	@if [ -f assets/uefi-ntfs.img ]; then \
		install -Dm644 assets/uefi-ntfs.img "$(DESTDIR)$(DATADIR)/rufy-linux/uefi-ntfs.img"; \
	fi
	install -dm755 \
		"$(DESTDIR)$(DATADIR)/bash-completion/completions" \
		"$(DESTDIR)$(DATADIR)/zsh/site-functions" \
		"$(DESTDIR)$(DATADIR)/fish/vendor_completions.d"
	@for target in rufy-linux rufy-linuxd $(if $(wildcard $(GUI_BIN)),rufy-linux-gui,); do \
		"$(CLI_BIN)" completions bash --bin "$$target" > "$(DESTDIR)$(DATADIR)/bash-completion/completions/$$target"; \
		"$(CLI_BIN)" completions zsh --bin "$$target" > "$(DESTDIR)$(DATADIR)/zsh/site-functions/_$$target"; \
		"$(CLI_BIN)" completions fish --bin "$$target" > "$(DESTDIR)$(DATADIR)/fish/vendor_completions.d/$$target.fish"; \
	done
	@man_tmp=$$(mktemp -d); \
	trap 'rm -rf "$$man_tmp"' EXIT; \
	"$(CLI_BIN)" manpages "$$man_tmp"; \
	for m in "$$man_tmp"/*.1; do \
		install -Dm644 "$$m" "$(DESTDIR)$(MANDIR)/man1/$$(basename "$$m")"; \
	done; \
	for m in "$$man_tmp"/*.8; do \
		install -Dm644 "$$m" "$(DESTDIR)$(MANDIR)/man8/$$(basename "$$m")"; \
	done
	@for lic in LICENSE THIRD_PARTY.md; do \
		[ -f "$$lic" ] && install -Dm644 "$$lic" "$(DESTDIR)$(DATADIR)/licenses/rufy-linux/$$lic"; \
	done
	@for doc in README.md CHANGELOG.md DBUS_API.md; do \
		[ -f "$$doc" ] && install -Dm644 "$$doc" "$(DESTDIR)$(DATADIR)/doc/rufy-linux/$$doc"; \
	done
	@if [ -z "$(DESTDIR)" ] && [ "$$(id -u)" -eq 0 ]; then \
		if command -v restorecon >/dev/null 2>&1; then \
			restorecon -RF \
				"$(BINDIR)/rufy-linux" \
				"$(BINDIR)/rufy-linuxd" \
				"$(BINDIR)/rufy-linux-gui" \
				"$(SYSTEMD_UNIT_DIR)/rufy-linuxd.service" \
				"$(DATADIR)/dbus-1" \
				"$(DATADIR)/polkit-1" \
				"$(DATADIR)/rufy-linux" \
				"$(DATADIR)/applications" \
				"$(DATADIR)/icons/hicolor" 2>/dev/null || true; \
		fi; \
		systemctl daemon-reload 2>/dev/null || true; \
		systemctl reload dbus-broker.service 2>/dev/null || systemctl reload dbus.service 2>/dev/null || true; \
		systemctl try-restart polkit.service 2>/dev/null || true; \
		gtk-update-icon-cache -q -t -f "$(DATADIR)/icons/hicolor" 2>/dev/null || true; \
		update-desktop-database -q "$(DATADIR)/applications" 2>/dev/null || true; \
	fi

uninstall:
	rm -f \
		"$(DESTDIR)$(BINDIR)/rufy-linux" \
		"$(DESTDIR)$(BINDIR)/rufy-linuxd" \
		"$(DESTDIR)$(BINDIR)/rufy-linux-gui" \
		"$(DESTDIR)$(SYSTEMD_UNIT_DIR)/rufy-linuxd.service" \
		"$(DESTDIR)$(DBUS_CONF_DIR)/io.github.rufylinux.Daemon1.conf" \
		"$(DESTDIR)$(DBUS_SVC_DIR)/io.github.rufylinux.Daemon1.service" \
		"$(DESTDIR)$(POLKIT_ACTION_DIR)/io.github.rufylinux.policy" \
		"$(DESTDIR)$(DATADIR)/applications/rufy-linux.desktop" \
		"$(DESTDIR)$(DATADIR)/icons/hicolor/scalable/apps/rufy-linux.svg" \
		"$(DESTDIR)$(DATADIR)/bash-completion/completions/rufy-linux" \
		"$(DESTDIR)$(DATADIR)/bash-completion/completions/rufy-linuxd" \
		"$(DESTDIR)$(DATADIR)/bash-completion/completions/rufy-linux-gui" \
		"$(DESTDIR)$(DATADIR)/zsh/site-functions/_rufy-linux" \
		"$(DESTDIR)$(DATADIR)/zsh/site-functions/_rufy-linuxd" \
		"$(DESTDIR)$(DATADIR)/zsh/site-functions/_rufy-linux-gui" \
		"$(DESTDIR)$(DATADIR)/fish/vendor_completions.d/rufy-linux.fish" \
		"$(DESTDIR)$(DATADIR)/fish/vendor_completions.d/rufy-linuxd.fish" \
		"$(DESTDIR)$(DATADIR)/fish/vendor_completions.d/rufy-linux-gui.fish" \
		"$(DESTDIR)$(MANDIR)/man1"/rufy-linux*.1 \
		"$(DESTDIR)$(MANDIR)/man8/rufy-linuxd.8"
	rm -rf \
		"$(DESTDIR)$(DATADIR)/rufy-linux" \
		"$(DESTDIR)$(DATADIR)/licenses/rufy-linux" \
		"$(DESTDIR)$(DATADIR)/doc/rufy-linux"
	@if [ -z "$(DESTDIR)" ] && [ "$$(id -u)" -eq 0 ]; then \
		systemctl daemon-reload 2>/dev/null || true; \
		systemctl reload dbus-broker.service 2>/dev/null || systemctl reload dbus.service 2>/dev/null || true; \
	fi

clean:
	$(CARGO) clean
