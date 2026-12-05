#!/bin/sh
# Prebuilt binaries for Debian and Devuan, built in a clean container.
#
#   scripts/package-deb.sh            # build dist/*.deb and a plain binary
#   scripts/package-deb.sh --test     # then install and run it on Debian 12,
#                                     # Debian 13, Devuan 5 and Devuan 6
#
# One package covers all four: it is built on Debian 12 (glibc 2.36, the
# oldest base) and has no systemd dependency. Needs docker (or podman via
# DOCKER=podman).
set -eu
cd "$(dirname "$0")/.."
docker=${DOCKER:-docker}
image=${BUILD_IMAGE:-docker.io/library/rust:1-slim-bookworm}
mkdir -p dist

$docker run --rm \
    -v "$PWD:/src:ro" -v "$PWD/dist:/out" \
    -e OUT_UID="$(id -u)" -e OUT_GID="$(id -g)" \
    -e DEB_REVISION="${DEB_REVISION:-1}" \
    -e SOURCE_DATE_EPOCH="$(git log -1 --format=%ct 2>/dev/null || date +%s)" \
    "$image" sh /src/packaging/debian/build-deb.sh

[ "${1:-}" = --test ] || exit 0

deb=$(ls -t dist/ekkisuwm_*.deb | head -1)
for target in docker.io/library/debian:bookworm docker.io/library/debian:trixie \
              docker.io/devuan/devuan:daedalus docker.io/devuan/devuan:excalibur; do
    printf '%-40s ' "$target"
    $docker run --rm -v "$PWD/dist:/dist:ro" "$target" sh -c '
        set -e
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq >/dev/null
        apt-get install -y -qq --no-install-recommends "/dist/$(basename "$1")" >/dev/null 2>&1
        v="$(ekkisuwm --version), $(ekkisuctl version | head -1)"
        c=$(ekkisuwm --check-config --config /usr/share/doc/ekkisuwm/examples/ekkisuwm.conf)
        alt=$(update-alternatives --query x-window-manager | grep -c "^Alternative: /usr/bin/ekkisuwm")
        echo "$v | $c | alternative=$alt | systemd-installed=$(dpkg -l systemd 2>/dev/null | grep -c ^ii || true)"
    ' sh "$deb" || echo FAILED
done
