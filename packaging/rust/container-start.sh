#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

install -d -m 0755 /run/sshd /run/mysecureshell
install -d -m 1777 /run/mysecureshell/sessions
if [ ! -e /run/mysecureshell/lock ]; then
    install -m 0644 /dev/null /run/mysecureshell/lock
fi
ssh-keygen -A
exec "$@"
