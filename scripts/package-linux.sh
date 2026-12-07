#!/usr/bin/env bash
# Build Linux release artifacts: standalone tarball, .deb, AppImage, and (if rpmbuild exists) .rpm.
# Usage: scripts/package-linux.sh [target-triple]   (default: host)
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET="${1:-}"
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
if [ -n "$TARGET" ]; then
  cargo build --release --locked -p tshare-gui --target "$TARGET"
  BIN="target/$TARGET/release"; ARCH="${TARGET%%-*}"
else
  cargo build --release --locked -p tshare-gui
  BIN="target/release"; ARCH="$(uname -m)"
fi
case "$ARCH" in x86_64) DEBARCH=amd64 ;; aarch64) DEBARCH=arm64 ;; *) DEBARCH="$ARCH" ;; esac
OUT="dist"; mkdir -p "$OUT"
STAGE=$(mktemp -d)

# 1. Standalone tarball
T="$STAGE/thunder-share-$VERSION-linux-$ARCH"
mkdir -p "$T"
cp "$BIN/tshare-gui" README.md "$T/"
cp packaging/linux/thunder-share.desktop packaging/linux/thunder-share.svg "$T/"
tar -C "$STAGE" -czf "$OUT/thunder-share-$VERSION-linux-$ARCH.tar.gz" "$(basename "$T")"

# 2. Debian package
D="$STAGE/deb"
install -Dm755 "$BIN/tshare-gui" "$D/usr/bin/tshare-gui"
install -Dm644 packaging/linux/thunder-share.desktop "$D/usr/share/applications/thunder-share.desktop"
install -Dm644 packaging/linux/thunder-share.svg "$D/usr/share/icons/hicolor/scalable/apps/thunder-share.svg"
for s in 32 48 64 128 256 512; do install -Dm644 "packaging/linux/icons/${s}x${s}/apps/thunder-share.png" "$D/usr/share/icons/hicolor/${s}x${s}/apps/thunder-share.png"; done
install -Dm644 README.md "$D/usr/share/doc/thunder-share/README.md"
# Thunderbolt link setup: link-local addressing and receive tuning (see packaging/linux/system/).
SYS=packaging/linux/system
install -Dm755 "$SYS/tune-thunderbolt-net" "$D/usr/lib/thunder-share/tune-thunderbolt-net"
install -Dm644 "$SYS/60-thunder-share.rules" "$D/usr/lib/udev/rules.d/60-thunder-share.rules"
install -Dm644 "$SYS/60-thunder-share.conf" "$D/usr/lib/sysctl.d/60-thunder-share.conf"
install -Dm600 "$SYS/thunder-share-thunderbolt.nmconnection" "$D/usr/lib/NetworkManager/system-connections/thunder-share-thunderbolt.nmconnection"
# Runtime dependencies from the binary itself: dpkg-shlibdeps when available, otherwise the
# newest GLIBC_x.y symbol version the binary needs (plus libgcc_s if it is linked).
deb_depends() {
  local bin deps="" tmp
  bin="$(readlink -f "$BIN/tshare-gui")"
  if command -v dpkg-shlibdeps >/dev/null; then
    tmp=$(mktemp -d); mkdir -p "$tmp/debian"; touch "$tmp/debian/control"
    deps=$(cd "$tmp" && dpkg-shlibdeps -O "$bin" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
    rm -rf "$tmp"
  fi
  if [ -z "$deps" ]; then
    local glibc
    glibc=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1)
    deps="libc6 (>= ${glibc:-2.17})"
    if objdump -p "$bin" | grep -q 'NEEDED.*libgcc_s'; then deps="$deps, libgcc-s1 | libgcc1"; fi
  fi
  echo "$deps"
}
DEPENDS=$(deb_depends)
echo "deb Depends: $DEPENDS"
mkdir -p "$D/DEBIAN"
cat > "$D/DEBIAN/control" <<CTRL
Package: thunder-share
Version: $VERSION
Section: net
Priority: optional
Architecture: $DEBARCH
Maintainer: thunder-share maintainers <maintainers@example.invalid>
Depends: $DEPENDS
Recommends: libgl1, libegl1, libxkbcommon0, libwayland-client0 | libx11-6, xdg-desktop-portal
Description: Direct computer-to-computer file sharing over Thunderbolt / USB4
 Encrypted, resumable, high-speed file transfers between Windows and Linux
 computers connected with a Thunderbolt or USB4 cable (thunderbolt-net).
CTRL
cat > "$D/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  sysctl -q -p /usr/lib/sysctl.d/60-thunder-share.conf || true
  udevadm control --reload-rules 2>/dev/null || true
  for i in /sys/class/net/thunderbolt*; do [ -e "$i" ] && /usr/lib/thunder-share/tune-thunderbolt-net "${i##*/}"; done
  command -v nmcli >/dev/null && nmcli connection reload 2>/dev/null || true
fi
exit 0
POST
cat > "$D/DEBIAN/postrm" <<'POST'
#!/bin/sh
set -e
if [ "$1" = remove ] || [ "$1" = purge ]; then
  udevadm control --reload-rules 2>/dev/null || true
  command -v nmcli >/dev/null && nmcli connection reload 2>/dev/null || true
fi
exit 0
POST
chmod 755 "$D/DEBIAN/postinst" "$D/DEBIAN/postrm"
dpkg-deb --root-owner-group --build "$D" "$OUT/thunder-share_${VERSION}_${DEBARCH}.deb" >/dev/null

# 3. AppImage (needs appimagetool on PATH or downloads it)
A="$STAGE/AppDir"
install -Dm755 "$BIN/tshare-gui" "$A/usr/bin/tshare-gui"
install -Dm644 packaging/linux/thunder-share.desktop "$A/thunder-share.desktop"
install -Dm644 packaging/linux/thunder-share.svg "$A/thunder-share.svg"
cat > "$A/AppRun" <<'RUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/tshare-gui" "$@"
RUN
chmod +x "$A/AppRun"
TOOL=$(command -v appimagetool || true)
if [ -z "$TOOL" ]; then
  TOOL="$STAGE/appimagetool"
  curl -fsSL -o "$TOOL" "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-$ARCH.AppImage" && chmod +x "$TOOL" || TOOL=""
fi
if [ -n "$TOOL" ]; then
  ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" "$A" "$OUT/.new.AppImage" >/dev/null 2>&1 && mv -f "$OUT/.new.AppImage" "$OUT/Thunder_Share-$VERSION-$ARCH.AppImage" \
    && echo "AppImage built" || echo "AppImage build failed (appimagetool)"
else
  echo "appimagetool unavailable; skipped AppImage"
fi

# 4. RPM (only when rpmbuild is installed: Fedora, or Debian/Ubuntu with the `rpm` package)
if command -v rpmbuild >/dev/null; then
  R="$STAGE/rpm"; mkdir -p "$R"/{BUILD,RPMS,SOURCES,SPECS,SRPMS}
  cp "$BIN/tshare-gui" packaging/linux/thunder-share.desktop packaging/linux/thunder-share.svg README.md "$R/SOURCES/"
  cp -r packaging/linux/icons "$R/SOURCES/icons"
  cp -r packaging/linux/system "$R/SOURCES/system"
  sed "s/@VERSION@/$VERSION/" packaging/linux/thunder-share.spec > "$R/SPECS/thunder-share.spec"
  rpmbuild --define "_topdir $R" --target "$ARCH" -bb "$R/SPECS/thunder-share.spec" >/dev/null
  cp "$R"/RPMS/*/*.rpm "$OUT/"
else
  echo "rpmbuild not found; skipped RPM"
fi
rm -rf "$STAGE"
ls -la "$OUT"
