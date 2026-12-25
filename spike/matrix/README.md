# matrix-sdk 0.21 spike (Phase 0 gate for the Writer server gateway)

Throwaway crate for `SPECs/server-mode-spec.md` §9.1 item 1 (the gate before the
`gateway` feature). It is standalone (`[workspace]` is empty) and is not a
member of the desktop build; it can be deleted once the gateway feature exists.

## What it proves

Two bot accounts on the same homeserver drive the six proofs end to end:

1. password login with a persisted session (sqlite store + saved session, restored after a client restart);
2. create a room with `m.room.encryption` (Megolm) in the initial state, before inviting; invite + join;
3. send and receive an encrypted message;
4. read the sender user id, sender device id and the device's verification state (unverified before SAS, verified after);
5. refuse an unencrypted room (join refused from the invite's stripped state; send and read refused on the joined state);
6. SAS verification (`m.key.verification.request` → ready → start → accept → key → emoji → mac → done) with the two sides scripted by two `matrix-sdk` clients and the emoji list + decimals printed as `GATEWAY_STATUS_SAS_EMOJIS <json>`.

Unit tests cover the pure parts: the unencrypted-room refusal predicates and the
SAS emoji status payload (`cargo test`).

## Homeserver expected

A local Synapse on `http://127.0.0.1:18008` (server name `localhost`), with two
registered users (`@bot:localhost`, `@verifier:localhost`). Example with Docker:

```sh
mkdir -p /tmp/synapse-data
docker run --rm -v /tmp/synapse-data:/data --entrypoint /bin/sh \
  ghcr.io/matrix-org/synapse:latest \
  -c "python -m synapse.app.homeserver --server-name localhost --config-path /data/homeserver.yaml --generate-config --report-stats=no"

# Point the generated config at /data, listen on all interfaces in the container,
# and set a throwaway registration secret:
sed -i \
  -e 's|bind_addresses: .*|bind_addresses: ["0.0.0.0"]|' \
  -e 's|/homeserver.pid|/data/homeserver.pid|g' \
  -e 's|/homeserver.db|/data/homeserver.db|g' \
  -e 's|/media_store|/data/media_store|g' \
  -e 's|/homeserver.log|/data/homeserver.log|g' \
  -e 's|^registration_shared_secret:.*|registration_shared_secret: <throwaway-secret>|' \
  /tmp/synapse-data/homeserver.yaml
sed -i 's|filename: /homeserver.log|filename: /data/homeserver.log|' /tmp/synapse-data/localhost.log.config
chmod -R 777 /tmp/synapse-data

docker run -d --name wc-p6-synapse -p 127.0.0.1:18008:8008 \
  -v /tmp/synapse-data:/data ghcr.io/matrix-org/synapse:latest

docker exec wc-p6-synapse register_new_matrix_user -c /data/homeserver.yaml \
  -u bot -p '<bot-password>' --no-admin http://localhost:8008
docker exec wc-p6-synapse register_new_matrix_user -c /data/homeserver.yaml \
  -u verifier -p '<verifier-password>' --no-admin http://localhost:8008
```

## Running the spike

```sh
cd spike/matrix
cargo test
rm -rf /tmp/wc-p6-matrix-store

MATRIX_HOMESERVER=http://127.0.0.1:18008 \
SPIKE_BOT_USER='@bot:localhost' SPIKE_BOT_PASSWORD='<bot-password>' \
SPIKE_VERIFIER_USER='@verifier:localhost' SPIKE_VERIFIER_PASSWORD='<verifier-password>' \
SPIKE_STORE_DIR=/tmp/wc-p6-matrix-store \
cargo run
```

The process prints one `PROOF*` line per proof and ends with `SPIKE_SIX_PROOFS_OK`
(exit 0). `SPIKE_STORE_DIR` holds the sqlite stores and `session.json` files
(access tokens, mode 0600) — it is local state and must never be committed.
The first run logs in with passwords; a later run with the same store restores
the session and device verification state from disk without a password.

`transcript-live-synapse.txt` is the redacted transcript of a fresh run against
the local Synapse above (user/device/room/event ids and emoji only; no
credentials or tokens).

## Known SDK nuance

`EncryptionInfo.verification_state` is derived from cross-signing (`SenderVerified`
needs the sender's identity cross-signed and verified), so after device-to-device
SAS without cross-signing it still reads `Unverified(UnsignedDevice)`. The
verified-device gate therefore checks `client.encryption().get_device(user, device).is_verified()`
(which includes SAS local trust: false before SAS, true after). See
`~/.pi/supervisor/reports/wc-server-mode-p6.md`.
