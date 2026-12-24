#!/bin/sh
# Verifies the /data/vault shared-write contract of SPECs/server-mode-spec.md §5.1 against the
# built writer-server image: pre-existing 0644 files and 0755 folders in a bind-mounted vault
# become group-writable after entrypoint.sh runs, so writer-agent (uid 1000) can edit existing
# notes and create notes inside host-created folders.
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
echo "OK: /data/vault is group-writable and editable by writer-agent"
