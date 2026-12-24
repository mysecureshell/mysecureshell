#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu
test -f /.dockerenv
test -f /run/mss-rust-test
fixture=/var/lib/mss-rust-test
install -d -o test -g test -m 0700 /home/test/mss-valgrind

cat > /usr/bin/mss-valgrind-shell <<'WRAPPER'
#!/bin/sh
exec /usr/bin/valgrind --leak-check=full --errors-for-leak-kinds=definite,indirect \
    --show-leak-kinds=definite,indirect --error-exitcode=97 --log-file=/home/test/mss-valgrind/session.log \
    /usr/bin/mysecureshell "$@"
WRAPPER
chmod 0755 /usr/bin/mss-valgrind-shell
usermod --shell /usr/bin/mss-valgrind-shell test

printf '%s\n' 'OpenSSH memory-check fixture' > /home/test/mss-valgrind.fixture
chmod 0644 /home/test/mss-valgrind.fixture
printf 'pwd\nls\nget /mss-valgrind.fixture %s/valgrind-download\nquit\n' "$fixture" | sftp -F /dev/null -P 22223 \
    -o BatchMode=yes -o StrictHostKeyChecking=yes \
    -o "UserKnownHostsFile=$fixture/known_hosts" -o IdentitiesOnly=yes \
    -i "$fixture/id_ed25519" -b - test@127.0.0.1
cmp /home/test/mss-valgrind.fixture "$fixture/valgrind-download"
grep 'ERROR SUMMARY: 0 errors' /home/test/mss-valgrind/session.log
usermod --shell /usr/bin/mysecureshell test
