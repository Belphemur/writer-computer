#!/bin/sh
# The only root step of the writer-server image (SPECs/server-mode-spec.md §5.1):
#  1. fix the /data ownership and modes the uid split needs;
#  2. exec `writer serve` as writer-host (uid 1001, primary group writer-agent gid 1000) with
#     ONLY CAP_SETUID and CAP_SETGID in the permitted/effective/inheritable/ambient/bounding
#     sets, so the host can setuid/setgid its agent children (uid/gid 1000) and nothing else.
# Every child clears its own capability sets before exec (the host spawn identity seam).
set -eu
# Host-created notes and folders under /data/vault stay group-writable (SPECs/server-mode-spec.md
# §5.1): the host and writer-agent share the writer-agent group, and an agent CLI running as
# writer-agent edits both existing and new notes.
umask 0002

install -d -o root -g root -m 0755 /data
# Host private state (0700 writer-host) and the vault directory shared with writer-agent (0770).
# /data/writer is the container's own state, so it is recursively owned by writer-host. The vault
# is the user's bind-mounted folder: its files keep their host owner, only their group becomes
# writer-agent (`chgrp -R`) and the tree is group-writable (`chmod -R g+rwX`), so the host user
# keeps ownership and both writer-host and writer-agent (gid 1000) can edit and create notes.
install -d -o writer-host -g writer-agent -m 0700 /data/writer
install -d -o writer-host -g writer-agent -m 0770 /data/vault
chown -R writer-host:writer-agent /data/writer
chgrp -R writer-agent /data/vault
chmod 0700 /data/writer
chmod 0770 /data/vault
chmod -R g+rwX /data/vault

# Agent-readable artifacts, outside the 0700 data dir. /data/agents itself is traversable by both
# identities; the agent-owned dirs are 0700 writer-agent, bin is 0775 group writer-agent, and
# skills is owned writer-host:writer-agent 0755 (files 0644).
install -d -o writer-host -g writer-agent -m 0755 /data/agents
for dir in claude opencode tmp home; do
  install -d -o writer-agent -g writer-agent -m 0700 "/data/agents/$dir"
  chown -R writer-agent:writer-agent "/data/agents/$dir"
  chmod 0700 "/data/agents/$dir"
done
install -d -o writer-agent -g writer-agent -m 0775 /data/agents/bin
chown -R writer-agent:writer-agent /data/agents/bin
chmod 0775 /data/agents/bin
install -d -o writer-host -g writer-agent -m 0755 /data/agents/skills
chown -R writer-host:writer-agent /data/agents/skills
find /data/agents/skills -type d -exec chmod 0755 {} +
find /data/agents/skills -type f -exec chmod 0644 {} +
ln -sfn /usr/local/bin/writer /data/agents/bin/writer
chown -h writer-agent:writer-agent /data/agents/bin/writer

# Host HOME and XDG dirs stay under /data (never /home).
export HOME=/data/writer
export XDG_DATA_HOME=/data/writer/.local/share
# Explicit container identity mode (the resolver also detects writer-host + CAP_SETUID/CAP_SETGID,
# and refuses startup if this signal is present without them).
export WRITER_SERVER_CONTAINER_IDENTITY=1

# setpriv: bounding set cut to the two caps, inheritable+ambient raised to them, effective and
# permitted end up as CAP_SETUID+CAP_SETGID because exec as uid 1001 (from root) keeps only the
# inheritable/ambient pair. Equivalent to capsh --caps='cap_setuid,cap_setgid+ep' --keep=1
# --user=writer-host --addamb=cap_setuid,cap_setgid.
exec setpriv \
  --reuid=1001 --regid=1000 --groups 1000 \
  --bounding-set=-all,+setuid,+setgid \
  --inh-caps=+setuid,+setgid \
  --ambient-caps=+setuid,+setgid \
  /usr/local/bin/writer serve --vault /data/vault --data-dir /data/writer --listen 0.0.0.0:8443
