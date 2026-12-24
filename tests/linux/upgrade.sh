#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

test -f /.dockerenv
test -f /run/mss-rust-test
test "$#" -eq 2
rust_binaries=$1
legacy_directory=$2
repository=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
fixture=/var/lib/mss-rust-test

# The installation fixture already created the two unprivileged accounts.
cp /etc/ssh/sftp_config "$fixture/original-sftp-config"
cat > /etc/ssh/sftp_config <<'CONFIG'
<Default>
    StayAtHome true
    VirtualChroot true
    Home /home/test
    LogFile /tmp/mysecureshell-upgrade.log
</Default>
CONFIG
cp /etc/ssh/sftp_config "$fixture/upgrade-sftp-config"
printf '%s\n' 'existing file across upgrade' > /home/test/mss-upgrade.txt
chmod 0644 /home/test/mss-upgrade.txt

get_existing_file() {
    scp -F /dev/null -P 22223 \
        -o BatchMode=yes -o StrictHostKeyChecking=yes \
        -o "UserKnownHostsFile=$fixture/known_hosts" -o IdentitiesOnly=yes \
        -i "$fixture/id_ed25519" test@127.0.0.1:/mss-upgrade.txt "$1"
}

# Stage the actual C binaries from the historical checkout as a Debian package.
legacy_root=$(mktemp -d)
install -d "$legacy_root/DEBIAN" "$legacy_root/usr/bin" "$legacy_root/etc/ssh"
install -m 0755 "$legacy_directory/mysecureshell" "$legacy_root/usr/bin/"
for utility in sftp-who sftp-state sftp-admin sftp-kill sftp-user sftp-verif; do
    install -m 0755 "$legacy_directory/utils/$utility" "$legacy_root/usr/bin/"
done
install -m 0644 "$repository/sftp_config" "$legacy_root/etc/ssh/sftp_config"
printf '%s\n' /etc/ssh/sftp_config > "$legacy_root/DEBIAN/conffiles"
cat > "$legacy_root/DEBIAN/control" <<CONTROL
Package: mysecureshell
Version: 2.0-1
Architecture: $(dpkg --print-architecture)
Maintainer: MySecureShell Team <teka2nerdman@users.sourceforge.net>
Description: Historical MySecureShell baseline for the upgrade fixture
CONTROL
dpkg-deb --root-owner-group --build "$legacy_root" "$fixture/legacy.deb"
dpkg --force-confold -i "$fixture/legacy.deb"
cp "$fixture/upgrade-sftp-config" /etc/ssh/sftp_config
rm -rf -- "$legacy_root"
get_existing_file "$fixture/before"
cmp /home/test/mss-upgrade.txt "$fixture/before"

sh "$repository/packaging/rust/build-deb.sh" "$rust_binaries" 2.0.0 "$fixture/rust.deb"
dpkg --force-confold -i "$fixture/rust.deb"
test "$(dpkg-query -W -f='${Version}' mysecureshell)" = 2.0.0
cmp /etc/ssh/sftp_config "$fixture/upgrade-sftp-config"
get_existing_file "$fixture/after"
cmp "$fixture/before" "$fixture/after"
/usr/bin/sftp-verif
/usr/bin/sftp-state stop
if get_existing_file "$fixture/stopped" 2>/dev/null; then
    echo 'a new session was accepted while the SFTP service was stopped' >&2
    exit 1
fi
/usr/bin/sftp-state start
get_existing_file "$fixture/restarted"
cmp "$fixture/after" "$fixture/restarted"

cp "$fixture/original-sftp-config" /etc/ssh/sftp_config
rm /home/test/mss-upgrade.txt
