#!/bin/sh
# Verifies the /data/vault shared-write contract of SPECs/server-mode-spec.md §5.1 against the
# built writer-server image: pre-existing 0644 files and 0755 folders in a bind-mounted vault
# become group-writable after entrypoint.sh runs (group writer-agent; owner and "other" bits kept,
# on the vault folder itself too), so writer-agent (uid 1000) can edit existing notes and create
# notes inside host-created folders. A new volume becomes writer-host's, and a vault the server
# cannot write stops the start with one plain line.
#
# Usage: packaging/docker/verify-vault-group-write.sh [image]
# Runs the image's real entrypoint with a temporary vault and data volume. Needs a Docker daemon;
# skips explicitly (exit 0 with SKIP) when docker is unavailable.
set -eu

image="${1:-writer-server:test}"
if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "SKIP vault-group-write-check: no reachable Docker daemon" >&2
  exit 0
fi

tmp=$(mktemp -d)
container=""
cleanup() {
  if [ -n "$container" ]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  if [ -d "$tmp" ]; then
    docker run --rm --entrypoint sh -v "$tmp:/cleanup" "$image" -c 'rm -rf /cleanup/*' >/dev/null 2>&1 || true
  fi
  rm -rf "$tmp" 2>/dev/null || true
}
trap cleanup EXIT

mkdir -p "$tmp/vault/hostdir"
printf 'existing note\n' > "$tmp/vault/existing.md"
chmod 0644 "$tmp/vault/existing.md"
chmod 0755 "$tmp/vault/hostdir"
mkdir -p "$tmp/data"
chmod 0700 "$tmp/data"
# Give the vault folder and its entries a host uid distinct from both container identities (12345)
# so a chown to writer-host 1001 or writer-agent 1000 is always caught.
docker run --rm --entrypoint sh -v "$tmp/vault:/vault" "$image" \
  -c 'chown 12345:12345 /vault /vault/existing.md /vault/hostdir && chmod 0755 /vault' >/dev/null

# A vault the server cannot write (a read-only mount, before anything changed its group): the start
# stops and says what to change.
if ro_out=$(docker run --rm -v "$tmp/vault:/data/vault:ro" "$image" 2>&1); then
  echo "FAIL: the server started on a read-only vault" >&2
  exit 1
fi
printf '%s\n' "$ro_out" | grep -q '^writer-server: the vault folder is not writable by the server' ||
  { echo "FAIL: a read-only vault was not explained: $ro_out" >&2; exit 1; }

# The same with an empty folder that root owns, which is taken for a new volume (a new network
# mount with root squash): the change it refuses does not end the start without a word.
mkdir "$tmp/empty"
docker run --rm --entrypoint chown -v "$tmp/empty:/empty" "$image" 0:0 /empty >/dev/null
if empty_out=$(docker run --rm -v "$tmp/empty:/data/vault:ro" "$image" 2>&1); then
  echo "FAIL: the server started on an empty read-only vault" >&2
  exit 1
fi
printf '%s\n' "$empty_out" | grep -q '^writer-server: the vault folder is not writable by the server' ||
  { echo "FAIL: an empty read-only vault was not explained: $empty_out" >&2; exit 1; }

# Start the real entrypoint; the health record may take a moment but the uid split and vault
# modes are applied before `writer serve` starts.
container=$(docker run -d \
  --name "writer-vault-check-$$" \
  -p 127.0.0.1::8443 \
  -v "$tmp/vault:/data/vault" \
  -v "$tmp/data:/data/writer" \
  "$image")

# Wait until the control listener answered health (the entrypoint has run by then), bounded.
tries=0
until docker exec --user writer-host:writer-agent "$container" \
    writer serve health --data-dir /data/writer >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 60 ]; then
    echo "FAIL: writer serve did not become healthy" >&2
    docker logs "$container" >&2 || true
    exit 1
  fi
  sleep 1
done

# The vault folder and what was in it keep their owner and "other" bits; the group becomes
# writer-agent and may write.
vault_attrs=$(docker exec --user writer-host:writer-agent "$container" stat -c '%u %g %a' /data/vault)
[ "$vault_attrs" = "12345 1000 775" ] ||
  { echo "FAIL: /data/vault is '$vault_attrs', expected 12345 1000 775 (owner and other bits kept)" >&2; exit 1; }
existing_attrs=$(docker exec --user writer-host:writer-agent "$container" stat -c '%u %g %a' /data/vault/existing.md)
[ "$existing_attrs" = "12345 1000 664" ] ||
  { echo "FAIL: existing.md attrs '$existing_attrs', expected 12345 1000 664 (owner kept)" >&2; exit 1; }
hostdir_attrs=$(docker exec --user writer-host:writer-agent "$container" stat -c '%u %g %a' /data/vault/hostdir)
[ "$hostdir_attrs" = "12345 1000 775" ] ||
  { echo "FAIL: hostdir attrs '$hostdir_attrs', expected 12345 1000 775 (owner kept)" >&2; exit 1; }

# Every file and folder in the vault must be group-writable (and folders group-traversable).
bad=$(docker exec --user writer-host:writer-agent "$container" sh -c 'find /data/vault -type f ! -perm -g+w; find /data/vault -type d ! -perm -g+rwx')
if [ -n "$bad" ]; then
  echo "FAIL: vault entries not group-writable after entrypoint:" >&2
  echo "$bad" >&2
  exit 1
fi

# writer-agent (uid 1000) edits the 0644 pre-existing note and creates in the 0755 folder.
docker exec --user writer-agent:writer-agent "$container" sh -c \
  'printf "edited by writer-agent\n" >> /data/vault/existing.md && printf "new\n" > /data/vault/hostdir/new.md'
# writer-host (uid 1001) creates a note and the umask keeps it group-writable for the agent.
docker exec --user writer-host:writer-agent "$container" sh -c \
  'umask 0002; printf "host note\n" > /data/vault/from-host.md'
docker exec --user writer-agent:writer-agent "$container" sh -c \
  'printf "agent append\n" >> /data/vault/from-host.md'

# A new volume has no owner to keep: it becomes writer-host's.
docker rm -f "$container" >/dev/null
container=$(docker run -d --name "writer-vault-new-$$" -p 127.0.0.1::8443 "$image")
tries=0
until [ "$(docker exec --user writer-host:writer-agent "$container" stat -c '%u %g %a' /data/vault 2>/dev/null)" = "1001 1000 770" ]; do
  tries=$((tries + 1))
  if [ "$tries" -ge 30 ]; then
    echo "FAIL: a new vault volume is not 1001 1000 770" >&2
    exit 1
  fi
  sleep 1
done
echo "OK: /data/vault is group-writable, keeps the owner and other bits of an existing folder, and is editable by writer-agent"
