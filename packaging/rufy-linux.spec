# For offline Fedora Copr / mock builds, generate the vendored crates tarball alongside the release tag:
#   cargo vendor && tar -czf rufy-linux-%{version}-vendor.tar.gz vendor/
Name:           rufy-linux
Version:        1.2.0
Release:        1%{?dist}
Summary:        Rufus-grade Linux & Windows ISO flasher, drive verifier, Polkit/D-Bus daemon, and GUI

License:        GPL-3.0-or-later
URL:            https://github.com/fifacollection71-cell/rufy-linux
Source0:        %{url}/archive/refs/tags/v%{version}.tar.gz#/%{name}-%{version}.tar.gz
Source1:        %{url}/releases/download/v%{version}/%{name}-%{version}-vendor.tar.gz

BuildRequires:  cargo
BuildRequires:  gcc
BuildRequires:  make
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(libudev)
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  rust >= 1.89
BuildRequires:  systemd-rpm-macros

Requires:       dbus
Requires:       e2fsprogs
Requires:       hicolor-icon-theme
Requires:       ntfs-3g
Requires:       ntfsprogs
Requires:       polkit
Requires:       systemd
Recommends:     xdg-desktop-portal

%description
rufy-linux is a reliable Linux and Windows ISO flasher using O_DIRECT + O_EXCL
and flock, a least-privilege Polkit/D-Bus daemon (rufy-linuxd), a counterfeit
USB drive verifier, and an optional native Wayland/X11 desktop GUI (iced).

%prep
%autosetup -n %{name}-%{version} -a 1
mkdir -p .cargo
cat > .cargo/config.toml << 'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

%build
export CARGO_TARGET_DIR=target
cargo build --release --frozen --features gui

%check
export CARGO_TARGET_DIR=target
cargo test --frozen --all-features

%install
make install PREFIX=%{_prefix} DESTDIR=%{buildroot} TARGET_DIR=target/release
# Installed via %%license and %%doc below
rm -rf %{buildroot}%{_datadir}/licenses/rufy-linux %{buildroot}%{_datadir}/doc/rufy-linux

%post
%systemd_post rufy-linuxd.service
systemctl reload dbus-broker.service >/dev/null 2>&1 || systemctl reload dbus.service >/dev/null 2>&1 || :
systemctl try-restart polkit.service >/dev/null 2>&1 || :

%preun
%systemd_preun rufy-linuxd.service

%postun
%systemd_postun_with_restart rufy-linuxd.service

%files
%license LICENSE THIRD_PARTY.md
%doc README.md CHANGELOG.md DBUS_API.md
%{_bindir}/rufy-linux
%{_bindir}/rufy-linuxd
%{_bindir}/rufy-linux-gui
%{_unitdir}/rufy-linuxd.service
%{_datadir}/dbus-1/system.d/io.github.rufylinux.Daemon1.conf
%{_datadir}/dbus-1/system-services/io.github.rufylinux.Daemon1.service
%{_datadir}/polkit-1/actions/io.github.rufylinux.policy
%{_datadir}/applications/rufy-linux.desktop
%{_datadir}/icons/hicolor/scalable/apps/rufy-linux.svg
%dir %{_datadir}/rufy-linux
%{_datadir}/rufy-linux/uefi-ntfs.img
%{_datadir}/bash-completion/completions/rufy-linux
%{_datadir}/bash-completion/completions/rufy-linuxd
%{_datadir}/bash-completion/completions/rufy-linux-gui
%{_datadir}/zsh/site-functions/_rufy-linux
%{_datadir}/zsh/site-functions/_rufy-linuxd
%{_datadir}/zsh/site-functions/_rufy-linux-gui
%{_datadir}/fish/vendor_completions.d/rufy-linux.fish
%{_datadir}/fish/vendor_completions.d/rufy-linuxd.fish
%{_datadir}/fish/vendor_completions.d/rufy-linux-gui.fish
%{_mandir}/man1/rufy-linux*.1*
%{_mandir}/man8/rufy-linuxd.8*

%changelog
* Tue Dec 01 2026 fifacollection71-cell - 1.2.0-1
- Fix GUI job cancellation D-Bus connection ownership and Fedora SELinux/polkit installation

* Tue Dec 01 2026 fifacollection71-cell - 1.1.1-1
- Fedora/Arch ntfsprogs fixes, pre-wipe mkfs checks, ntfs-3g fallback, and pre-auth daemon validation

* Tue Dec 01 2026 Sugata <sugata at example dot com> - 1.1.0-1
- Initial Fedora RPM package for rufy-linux 1.1.0
