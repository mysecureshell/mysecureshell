#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
set -eu

test "$#" -eq 1
container=$(docker run --detach --network none "$1")
trap 'docker rm --force "$container" >/dev/null' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if ! docker exec -i "$container" sh -se <<'CONTAINER'
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

ssh-keygen -q -t ed25519 -N '' -f "$work/client"
install -m 0644 "$work/client.pub" /etc/mysecureshell/authorized_keys/mssuser

sftp_session() {
    sftp -F /dev/null -b - -o BatchMode=yes -o ConnectTimeout=2 \
        -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
        -o "UserKnownHostsFile=$work/known_hosts" -i "$work/client" mssuser@127.0.0.1
}

wait_for_session_end() {
    # The supplied policy allows one session per account. The SSH client can
    # finish before sshd has closed the old subsystem's input and reaped it.
    for attempt in $(seq 1 50); do
        sessions=$(sftp-who --sftp-kill) || return 1
        if [ -z "$sessions" ]; then return 0; fi
        sleep 0.1
    done
    printf 'Sessions still active after disconnect:\n%s\n' "$sessions" >&2
    return 1
}

expect_rejected() {
    if mysecureshell --configtest > "$work/configtest.log" 2>&1; then
        echo "The validator accepted $1." >&2
        return 1
    fi
    if printf 'pwd\nquit\n' | sftp_session > "$work/rejected.log" 2>&1; then
        echo "The image accepted a session with $1." >&2
        return 1
    fi
    echo "The validator and server rejected $1."
}

for attempt in $(seq 1 15); do
    if [ -s /etc/ssh/ssh_host_ed25519_key.pub ]; then
        sed 's/^/127.0.0.1 /' /etc/ssh/ssh_host_ed25519_key.pub > "$work/known_hosts"
        if printf 'pwd\nquit\n' | sftp_session > "$work/ready.log" 2>&1; then
            break
        fi
    fi
    if [ "$attempt" -eq 15 ]; then
        if [ -f "$work/ready.log" ]; then cat "$work/ready.log" >&2; fi
        echo 'The production image did not accept a session with the test key.' >&2
        exit 1
    fi
    sleep 1
done

wait_for_session_end
/usr/sbin/sshd -T -f /etc/ssh/mysecureshell_sshd_config > "$work/sshd-effective"
grep -qx 'permitrootlogin no' "$work/sshd-effective"
grep -qx 'passwordauthentication no' "$work/sshd-effective"
printf 'Runtime image SFTP fixture\n' > "$work/source"
printf 'put %s/source /smoke.txt\nls /smoke.txt\nget /smoke.txt %s/download\nquit\n' \
    "$work" "$work" | sftp_session
cmp "$work/source" "$work/download"

wait_for_session_end
yaml=/etc/mysecureshell/smoke.yaml
selector=/etc/mysecureshell/config-path
mysecureshell --convert-config /etc/ssh/sftp_config "$yaml"
chmod 0644 "$yaml"
runuser -u mssuser -- mysecureshell --config "$yaml" --configtest
printf '%s\n' "$yaml" > "$work/config-path"
install -m 0644 "$work/config-path" "$selector"
printf 'get /smoke.txt %s/yaml-download\nquit\n' "$work" | sftp_session
cmp "$work/source" "$work/yaml-download"

wait_for_session_end
chmod 0666 "$selector"
expect_rejected 'a YAML selector writable by other users'
chmod 0644 "$selector"

cp "$yaml" "$work/valid.yaml"
printf 'version: 1\nrules: invalid\n' > "$yaml"
expect_rejected 'invalid active YAML'
cat "$work/valid.yaml" > "$yaml"
printf 'get /smoke.txt %s/restored-download\nquit\n' "$work" | sftp_session
cmp "$work/source" "$work/restored-download"

echo 'Production image checks passed.'
CONTAINER
then
    docker logs "$container" >&2
    exit 1
fi
