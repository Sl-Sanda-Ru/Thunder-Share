# The binary is prebuilt and stripped by cargo; there is nothing to extract debug info from.
%global debug_package %{nil}

Name:           thunder-share
Version:        @VERSION@
Release:        1%{?dist}
Summary:        Direct computer-to-computer file sharing over Thunderbolt / USB4
License:        MIT OR Apache-2.0
Source0:        tshare-gui
Source1:        thunder-share.desktop
Source2:        thunder-share.svg
Source3:        README.md
Recommends:     mesa-libGL, mesa-libEGL, libxkbcommon, xdg-desktop-portal

%description
Encrypted, resumable, high-speed file transfers between Windows and Linux
computers connected with a Thunderbolt or USB4 cable (thunderbolt-net).

%prep
%build
%install
install -Dm755 %{SOURCE0} %{buildroot}%{_bindir}/tshare-gui
install -Dm644 %{SOURCE1} %{buildroot}%{_datadir}/applications/thunder-share.desktop
install -Dm644 %{SOURCE2} %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/thunder-share.svg
install -Dm644 %{SOURCE3} %{buildroot}%{_docdir}/thunder-share/README.md
# PNG sizes match the .deb (copied to SOURCES/icons by scripts/package-linux.sh).
for s in 32 48 64 128 256 512; do
  install -Dm644 %{_sourcedir}/icons/${s}x${s}/apps/thunder-share.png %{buildroot}%{_datadir}/icons/hicolor/${s}x${s}/apps/thunder-share.png
done
# Thunderbolt link setup (copied to SOURCES/system by scripts/package-linux.sh).
install -Dm755 %{_sourcedir}/system/tune-thunderbolt-net %{buildroot}%{_prefix}/lib/thunder-share/tune-thunderbolt-net
install -Dm644 %{_sourcedir}/system/60-thunder-share.rules %{buildroot}%{_prefix}/lib/udev/rules.d/60-thunder-share.rules
install -Dm644 %{_sourcedir}/system/60-thunder-share.conf %{buildroot}%{_prefix}/lib/sysctl.d/60-thunder-share.conf
install -Dm600 %{_sourcedir}/system/thunder-share-thunderbolt.nmconnection %{buildroot}%{_prefix}/lib/NetworkManager/system-connections/thunder-share-thunderbolt.nmconnection

%post
sysctl -q -p %{_prefix}/lib/sysctl.d/60-thunder-share.conf || :
udevadm control --reload-rules 2>/dev/null || :
for i in /sys/class/net/thunderbolt*; do [ -e "$i" ] && %{_prefix}/lib/thunder-share/tune-thunderbolt-net "${i##*/}"; done; :
command -v nmcli >/dev/null && nmcli connection reload 2>/dev/null || :

%postun
udevadm control --reload-rules 2>/dev/null || :
command -v nmcli >/dev/null && nmcli connection reload 2>/dev/null || :

%files
%{_bindir}/tshare-gui
%{_datadir}/applications/thunder-share.desktop
%{_datadir}/icons/hicolor/scalable/apps/thunder-share.svg
%{_datadir}/icons/hicolor/*/apps/thunder-share.png
%doc %{_docdir}/thunder-share/README.md
%{_prefix}/lib/thunder-share/tune-thunderbolt-net
%{_prefix}/lib/udev/rules.d/60-thunder-share.rules
%{_prefix}/lib/sysctl.d/60-thunder-share.conf
%attr(0600,root,root) %{_prefix}/lib/NetworkManager/system-connections/thunder-share-thunderbolt.nmconnection
