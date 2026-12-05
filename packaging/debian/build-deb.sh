#!/bin/sh
# Builds ekkisuwm_<version>-<rev>_<arch>.deb. Runs inside a clean Debian
# container (see scripts/package-deb.sh); the source is mounted read-only at
# /src and the package is written to /out.
#
# Built on the oldest supported base (Debian 12 "bookworm", glibc 2.36), the
# one package installs on Debian 12 and 13 and on Devuan 5 "daedalus" and
# 6 "excalibur". Nothing here depends on systemd.
set -eu

rev=${DEB_REVISION:-1}
uid=${OUT_UID:-0}
gid=${OUT_GID:-0}

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
    build-essential pkg-config dpkg-dev fakeroot file \
    libepoxy-dev libx11-dev libxcomposite-dev libxdamage-dev libxfixes-dev libxext-dev \
    >/dev/null

# Build in a copy: never write into the mounted source tree.
mkdir -p /build && cp -a /src/. /build/
cd /build
rm -rf target dist
cargo build --release --locked

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
arch=$(dpkg --print-architecture)
pkg=ekkisuwm_${version}-${rev}_${arch}
root=/build/pkg/$pkg
doc=$root/usr/share/doc/ekkisuwm

install -Dm755 target/release/ekkisuwm "$root/usr/bin/ekkisuwm"
install -Dm755 target/release/ekkisuctl "$root/usr/bin/ekkisuctl"
strip --strip-unneeded "$root/usr/bin/ekkisuwm" "$root/usr/bin/ekkisuctl"
install -Dm644 packaging/ekkisuwm.desktop "$root/usr/share/xsessions/ekkisuwm.desktop"
install -Dm644 packaging/ekkisuwm-safe.desktop "$root/usr/share/xsessions/ekkisuwm-safe.desktop"
install -Dm644 assets/logo.svg "$root/usr/share/icons/hicolor/scalable/apps/ekkisuwm.svg"
install -Dm644 assets/logo-512.png "$root/usr/share/icons/hicolor/512x512/apps/ekkisuwm.png"
install -Dm644 packaging/debian/copyright "$doc/copyright"
install -Dm644 LICENSE "$doc/LICENSE"
install -Dm644 README.md "$doc/README.md"
install -Dm644 HUMAN.md "$doc/HUMAN.md"
install -Dm644 ekkisuwm.conf "$doc/examples/ekkisuwm.conf"
date=$(date -R -u -d "@${SOURCE_DATE_EPOCH:-$(date +%s)}")
printf 'ekkisuwm (%s-%s) unstable; urgency=medium\n\n  * Prebuilt release %s.\n\n -- ekkisuwm contributors <noreply@github.com>  %s\n' \
    "$version" "$rev" "$version" "$date" | gzip -9n > "$doc/changelog.Debian.gz"

# Shared-library dependencies, worked out from the binary itself.
mkdir -p debian
printf 'Source: ekkisuwm\n\nPackage: ekkisuwm\nArchitecture: any\n' > debian/control
depends=$(dpkg-shlibdeps -O -e"$root/usr/bin/ekkisuwm" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
size=$(du -sk "$root" | cut -f1)

mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: ekkisuwm
Version: $version-$rev
Architecture: $arch
Maintainer: ekkisuwm contributors <noreply@github.com>
Installed-Size: $size
Depends: $depends
Recommends: xterm, fonts-dejavu-core, x11-xserver-utils
Suggests: xserver-xephyr, xdotool
Provides: x-window-manager
Section: x11
Priority: optional
Homepage: https://github.com/gab-luz/ekkisuwm
Description: Hyprland-class tiling window manager and compositor for X11
 ekkisuwm tiles windows the way Hyprland does (dwindle and master layouts,
 workspaces, special workspaces, window rules) and composites them itself
 with OpenGL: rounded corners, gradient borders, shadows, Kawase blur and
 animations for every change.
 .
 It runs on X.Org and XLibre, reads Hyprland-style configuration, serves the
 i3 IPC protocol for bars, and hands the screen directly to fullscreen
 games, including Vulkan and Proton titles.
CONTROL

cat > "$root/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
# Priority 10: below i3 (20) and every other WM, so installing ekkisuwm never
# changes the system's default window manager. It is only an option, picked
# from the login screen's session menu.
if [ "$1" = configure ]; then
    update-alternatives --install /usr/bin/x-window-manager x-window-manager /usr/bin/ekkisuwm 10
fi
POSTINST
cat > "$root/DEBIAN/prerm" <<'PRERM'
#!/bin/sh
set -e
if [ "$1" = remove ] || [ "$1" = deconfigure ]; then
    update-alternatives --remove x-window-manager /usr/bin/ekkisuwm
fi
PRERM
chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/prerm"

mkdir -p /out
dpkg-deb --root-owner-group -Zxz --build "$root" "/out/$pkg.deb"
# Plain binaries for other distributions, in one tarball.
tarball=ekkisuwm-$version-linux-$arch.tar.gz
mkdir -p "/build/tar/ekkisuwm-$version"
cp "$root/usr/bin/ekkisuwm" "$root/usr/bin/ekkisuctl" packaging/ekkisuwm.desktop \
   packaging/ekkisuwm-safe.desktop ekkisuwm.conf LICENSE README.md "/build/tar/ekkisuwm-$version/"
tar -C /build/tar --owner=0 --group=0 --sort=name -czf "/out/$tarball" "ekkisuwm-$version"
cd /out
sha256sum "$pkg.deb" "$tarball" > "SHA256SUMS-$version-$arch"
chown "$uid:$gid" "$pkg.deb" "$tarball" "SHA256SUMS-$version-$arch"
dpkg-deb --info "$pkg.deb" | sed -n '/Package:/,/Homepage:/p'
