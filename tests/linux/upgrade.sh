#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

test -f /.dockerenv
test -f /run/mss-rust-test
test "$#" -eq 2
rust_binaries=$1
legacy_package=$2
repository=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
fixture=/var/lib/mss-rust-test
legacy_version=$(dpkg-deb --field "$legacy_package" Version)
rust_version=$("$rust_binaries/mysecureshell" --version)
rust_version=${rust_version#MySecureShell is version }
dpkg --compare-versions "$rust_version" gt "$legacy_version"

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

# Install Debian's archived implementation with its conffile and maintainer scripts.
dpkg --force-confold -i "$legacy_package"
cp "$fixture/upgrade-sftp-config" /etc/ssh/sftp_config
get_existing_file "$fixture/before"
cmp /home/test/mss-upgrade.txt "$fixture/before"

sh "$repository/packaging/rust/build-deb.sh" "$rust_binaries" "$rust_version" "$fixture/rust.deb"
dpkg --force-confold -i "$fixture/rust.deb"
test "$(dpkg-query -W -f='${Version}' mysecureshell)" = "$rust_version"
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
