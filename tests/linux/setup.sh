#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# The XML fixtures use the historical /etc/ssh and /home/test paths.
set -eu

test -f /.dockerenv
test "$(id -u)" -eq 0
test "$#" -eq 1
binaries=$1
repository=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)

sh "$repository/packaging/rust/install.sh" "$binaries" ''

if ! getent group test >/dev/null; then
    groupadd -g 3003 test
fi
group_id=3004
for group in group1 group2 group3 group4 group5 group6; do
    if ! getent group "$group" >/dev/null; then
        groupadd -g "$group_id" "$group"
    fi
    group_id=$((group_id + 1))
done

for user_id in 4002:test 4003:test2; do
    account=${user_id#*:}
    uid=${user_id%:*}
    if ! getent passwd "$account" >/dev/null; then
        useradd --create-home --uid "$uid" --gid test --shell /usr/bin/mysecureshell "$account"
    else
        usermod --shell /usr/bin/mysecureshell "$account"
    fi
    passwd -d "$account" >/dev/null
    chmod 0755 "/home/$account"
done
usermod -a -G group6 test
install -d -m 0700 -o test -g test /home/test/.cache

install -d -m 0755 /run/sshd /run/mysecureshell /var/lib/mss-rust-test
install -d -m 1777 /run/mysecureshell/sessions
install -m 0644 /dev/null /run/mysecureshell/lock
touch /run/mss-rust-test

fixture=/var/lib/mss-rust-test
ssh-keygen -q -t ed25519 -N '' -f "$fixture/id_ed25519"
ssh-keygen -q -t ed25519 -N '' -f "$fixture/host_ed25519"
cp "$fixture/id_ed25519.pub" "$fixture/authorized_keys"
chmod 0644 "$fixture/authorized_keys"
awk '{print "[127.0.0.1]:22223 " $1 " " $2}' "$fixture/host_ed25519.pub" > "$fixture/known_hosts"
if ! grep -qxF /usr/bin/mysecureshell /etc/shells; then
    printf '%s\n' /usr/bin/mysecureshell >> /etc/shells
fi

cat > "$fixture/sshd_config" <<'CONFIG'
Port 22223
ListenAddress 127.0.0.1
HostKey /var/lib/mss-rust-test/host_ed25519
AuthorizedKeysFile /var/lib/mss-rust-test/authorized_keys
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers test test2
DisableForwarding yes
Subsystem sftp /usr/bin/mysecureshell -c sftp-server
CONFIG

if [ -n "${MSS_TEST_PROFILE_FILE:-}" ]; then
    printf 'SetEnv LLVM_PROFILE_FILE=%s\n' "$MSS_TEST_PROFILE_FILE" >> "$fixture/sshd_config"
fi

/usr/sbin/sshd -t -f "$fixture/sshd_config"
/usr/sbin/sshd -E "$fixture/sshd.log" -f "$fixture/sshd_config"
