#!/bin/sh
# Verifies whose the vault is (SPECs/server-mode-spec.md §5.1) against a built writer-server image:
# the server runs as the owner of the vault folder and changes no file of that owner; a file of
# somebody else becomes the server's; PUID and PGID choose another user, and PGID alone changes no
# file; a new volume is 1000:1000;
# and a vault the server cannot write stops the start with one plain line.
#
# Usage: sh packaging/docker/verify-vault-owner.sh [image]
# Needs a Docker daemon; skips explicitly (exit 0 with SKIP) when there is none.
set -eu

image="${1:-writer-server:test}"
if ! command -v docker >/dev/null 2>&1 || ! docker info >/dev/null 2>&1; then
  echo "SKIP vault-owner-check: no reachable Docker daemon" >&2
  exit 0
fi

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

vault="writer-vault-check-$$"
container="writer-vault-check-$$"
cleanup() {
  docker rm -f -v "$container" >/dev/null 2>&1 || true
  docker volume rm -f "$vault" >/dev/null 2>&1 || true
}
trap cleanup EXIT

# As root, with the vault and no server.
in_vault() {
  docker run --rm --entrypoint sh -v "$vault:/data/vault" "$image" -c "$1"
}

# Usage: assert_refused <what>: on a read-only vault.
assert_refused() {
  if out=$(docker run --rm --tmpfs /run:exec -v "$vault:/data/vault:ro" "$image" 2>&1); then
    fail "the server started on $1"
  fi
  printf '%s\n' "$out" | grep -q '^writer-server: the vault folder is not writable by the server' ||
    fail "$1 was not explained: $out"
}

# Usage: assert_owners <expected> [option of docker run...]: starts the server and lists the vault.
assert_owners() {
  want=$1
  shift
  docker rm -f -v "$container" >/dev/null 2>&1 || true
  docker run -d --name "$container" --tmpfs /run:exec -p 127.0.0.1::8443 "$@" "$image" >/dev/null
  tries=0
  until docker exec --user writer-host:writer-agent "$container" writer serve health --data-dir /data/writer >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ "$tries" -lt 90 ] || { docker logs "$container" >&2; fail "writer serve did not become healthy"; }
    sleep 1
  done
  got=$(docker exec --user writer-host:writer-agent "$container" sh -c '
    cd /data/vault && id -u && id -g && for f in . notes notes/mine.md notes/theirs.md; do
      if [ -e "$f" ]; then stat -c "%n %u %g %a" "$f"; fi
    done' | tr '\n' ',')
  [ "$got" = "$want" ] || fail "expected '$want', got '$got'"
}

docker volume create "$vault" >/dev/null
in_vault 'mkdir /data/vault/notes && echo mine > /data/vault/notes/mine.md && echo theirs > /data/vault/notes/theirs.md
  chown -R 1500:1600 /data/vault && chown 4242:4242 /data/vault/notes/theirs.md
  chmod 0755 /data/vault /data/vault/notes && chmod 0640 /data/vault/notes/mine.md && chmod 0644 /data/vault/notes/theirs.md
  chgrp 1700 /data/vault/notes/mine.md'
assert_refused "a read-only vault"

assert_owners "1500,1600,. 1500 1600 755,notes 1500 1600 755,notes/mine.md 1500 1700 640,notes/theirs.md 1500 1600 644," \
  -v "$vault:/data/vault"
docker exec --user writer-host:writer-agent "$container" sh -c 'echo more >> /data/vault/notes/theirs.md'
echo "OK: the server runs as the vault's owner, keeps what that owner has, and takes the rest"

assert_owners "2000,2100,. 2000 2100 755,notes 2000 2100 755,notes/mine.md 2000 2100 640,notes/theirs.md 2000 2100 644," \
  -v "$vault:/data/vault" -e PUID=2000 -e PGID=2100
echo "OK: PUID and PGID choose another user"

# what is the user's already is not looked at again, whatever its group: a large vault is not rewritten
assert_owners "2000,2200,. 2000 2100 755,notes 2000 2100 755,notes/mine.md 2000 2100 640,notes/theirs.md 2000 2100 644," \
  -v "$vault:/data/vault" -e PUID=2000 -e PGID=2200
echo "OK: PGID alone changes the server's group and no file"

docker rm -f -v "$container" >/dev/null
docker volume rm "$vault" >/dev/null
docker volume create "$vault" >/dev/null
in_vault 'chown root:root /data/vault'
assert_refused "an empty read-only vault"
assert_owners "1000,1000,. 1000 1000 755,"
echo "OK: a new vault volume belongs to 1000:1000"
