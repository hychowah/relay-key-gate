#!/bin/bash
# Installs or upgrades key-gate from this checkout. Run it with sudo, after
# building as yourself: cargo build --release --locked
#
# It guarantees:
# - Root never runs cargo or anything in target/: it only reads the two
#   release binaries' dates and ELF headers, and copies them. It refuses
#   binaries older than the sources, and binaries with an RPATH or RUNPATH,
#   which would make the loader search a path of their own for libraries.
# - The installed binaries are root-owned copies outside the checkout, so
#   nothing root or the service runs comes from a path the user can write.
#   Each is copied to a temporary name beside its final path and renamed
#   into place, so a crash leaves the old binary or the new one.
# - The store folder /var/lib/key-gate is root:key-gate with mode 2750 (see
#   src/store.rs). The installer never reads, writes or deletes the store.
# - Running it again changes only the binaries and restarts the service: the
#   user, group, folders, rule and unit are created once and left as they
#   are, or rewritten with the same content and modes.
# It never changes, moves or chowns your files.

set -euo pipefail

checkout="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd "$checkout"

refuse() {
    echo "install.sh: $1" >&2
    exit 1
}

for bin in key-gate key-gate-serve; do
    path="target/release/$bin"
    [ -f "$path" ] || refuse "$path is missing; build first, as yourself: cargo build --release --locked"
    newer="$(find src Cargo.toml Cargo.lock -type f -newer "$path" -print -quit)"
    [ -z "$newer" ] || refuse "$path is older than $newer; build first, as yourself: cargo build --release --locked"
    dynamic="$(readelf -d "$path")"
    if grep -Eq '\((RPATH|RUNPATH)\)' <<<"$dynamic"; then
        refuse "$path has an RPATH or RUNPATH; build it with the system linker"
    fi
done

[ "$(id -u)" -eq 0 ] || refuse "run it as root: sudo deploy/install.sh"

# key-gate's own user: a system user with no home and no login, in the
# nordvpn group so it can ask NordVPN whether it is connected.
getent group key-gate >/dev/null || groupadd --system key-gate
getent passwd key-gate >/dev/null ||
    useradd --system --gid key-gate --no-create-home --home-dir /nonexistent \
        --shell /usr/sbin/nologin key-gate
case " $(id -nG key-gate) " in
    *" nordvpn "*) ;;
    *) usermod --append --groups nordvpn key-gate ;;
esac

install -d -o root -g key-gate -m 2750 /var/lib/key-gate
install -d -o root -g root -m 0755 /usr/local/lib/key-gate

install -o root -g root -m 0755 target/release/key-gate /usr/local/sbin/.key-gate.new
mv -f /usr/local/sbin/.key-gate.new /usr/local/sbin/key-gate
install -o root -g root -m 0755 target/release/key-gate-serve /usr/local/lib/key-gate/.key-gate-serve.new
mv -f /usr/local/lib/key-gate/.key-gate-serve.new /usr/local/lib/key-gate/key-gate-serve

install -o root -g root -m 0644 deploy/firewall.nft /usr/local/lib/key-gate/firewall.nft
install -o root -g root -m 0644 deploy/key-gate.service /etc/systemd/system/key-gate.service

systemctl daemon-reload
systemctl enable --quiet key-gate.service
systemctl restart key-gate.service

echo "service: $(systemctl is-active key-gate.service || true)"
if nft list table inet key_gate >/dev/null 2>&1; then
    echo "firewall: table inet key_gate loaded"
else
    echo "firewall: table inet key_gate MISSING"
fi
echo "nordvpn as key-gate: $(runuser -u key-gate -- env -i HOME=/run/key-gate /usr/bin/nordvpn status 2>&1 | head -n 1 || true)"
