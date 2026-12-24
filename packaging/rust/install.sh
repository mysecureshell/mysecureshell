#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

if [ "$#" -ne 2 ]; then
    echo "Usage: $0 RUST_BINARY_DIRECTORY DESTDIR" >&2
    exit 2
fi

binaries=$1
destination=$2
source_directory=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
programs="mysecureshell sftp-admin sftp-kill sftp-state sftp-user sftp-verif sftp-who"

for program in $programs; do
    test -x "$binaries/$program"
done

install -d "$destination/usr/bin" "$destination/etc/ssh" "$destination/etc/mysecureshell" \
    "$destination/usr/lib/tmpfiles.d" "$destination/usr/share/doc/mysecureshell"

for program in $programs; do
    install -m 0755 "$binaries/$program" "$destination/usr/bin/$program"
done

if [ ! -e "$destination/etc/ssh/sftp_config" ] && [ ! -L "$destination/etc/ssh/sftp_config" ] &&
   [ ! -e "$destination/etc/sshd/sftp_config" ] && [ ! -L "$destination/etc/sshd/sftp_config" ]; then
    install -m 0644 "$source_directory/sftp_config" "$destination/etc/ssh/sftp_config"
fi
install -m 0644 "$source_directory/sftp_config.example.yaml" "$destination/usr/share/doc/mysecureshell/"
install -m 0644 "$source_directory/packaging/rust/mysecureshell.conf" "$destination/usr/lib/tmpfiles.d/"
