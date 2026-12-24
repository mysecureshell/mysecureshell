Docker
======

Build the image from the repository root::

    docker build -t mysecureshell-rust .

The image accepts SSH public keys for the ``mssuser`` account. Mount an existing
readable public key file and expose the service on loopback for a local trial::

    docker run --detach --name mysecureshell-demo \
        --publish 127.0.0.1:22222:22 \
        --mount "type=bind,source=$HOME/.ssh/id_ed25519.pub,target=/etc/mysecureshell/authorized_keys/mssuser,readonly" \
        mysecureshell-rust

Use the matching private key on the client. Before accepting the first
connection, compare the SSH host key fingerprint displayed by the client with
the one printed by the container::

    docker exec mysecureshell-demo ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
    sftp -P 22222 -o IdentitiesOnly=yes -i "$HOME/.ssh/id_ed25519" mssuser@127.0.0.1

Inspect connected sessions with ``docker exec mysecureshell-demo sftp-who``.
The server loads ``/etc/ssh/sftp_config`` by default.
