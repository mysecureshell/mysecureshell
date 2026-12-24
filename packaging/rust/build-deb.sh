#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

if [ "$#" -ne 3 ]; then
    echo "Usage: $0 RUST_BINARY_DIRECTORY VERSION OUTPUT.deb" >&2
    exit 2
fi
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT HUP INT TERM
version=$2
dpkg --validate-version "$version"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
sh "$here/install.sh" "$1" "$root"
install -d "$root/DEBIAN"
architecture=$(dpkg --print-architecture)
cat > "$root/DEBIAN/control" <<CONTROL
Package: mysecureshell
Version: $version
Section: net
Priority: optional
Architecture: $architecture
Maintainer: MySecureShell Team <teka2nerdman@users.sourceforge.net>
Depends: libc6, openssh-server
Description: MySecureShell SFTP subsystem for OpenSSH
 SFTP account policy, transfer restrictions and administrative tools.
CONTROL
printf '%s\n' /etc/ssh/sftp_config > "$root/DEBIAN/conffiles"
cat > "$root/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -eu
if [ "$1" = configure ]; then
    if command -v systemd-tmpfiles >/dev/null; then
        systemd-tmpfiles --create /usr/lib/tmpfiles.d/mysecureshell.conf
    else
        install -d -m 0755 /run/mysecureshell
        install -d -m 1777 /run/mysecureshell/sessions
        if [ ! -e /run/mysecureshell/lock ]; then
            install -m 0644 /dev/null /run/mysecureshell/lock
        fi
    fi
    if command -v add-shell >/dev/null; then
        add-shell /usr/bin/mysecureshell
    fi
fi
POSTINST
chmod 0755 "$root/DEBIAN/postinst"
dpkg-deb --root-owner-group --build "$root" "$3"
