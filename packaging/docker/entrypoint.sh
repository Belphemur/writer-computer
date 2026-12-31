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

# The desktop's setup shows the last `writer-server: ` line as the reason a server did not start, so
# no failure ends without one: `refuse` says why, and what fails without it is named by `step`.
step="its data folder (/data) could not be prepared"
trap '[ "$?" = 0 ] || echo "writer-server: $step" >&2' EXIT
refuse() {
  trap - EXIT
  echo "writer-server: $1" >&2
  exit 1
}

install -d -o root -g root -m 0755 /data
# Host private state (0700 writer-host): the container's own, so recursively owned by writer-host.
install -d -o writer-host -g writer-agent -m 0700 /data/writer
chown -R writer-host:writer-agent /data/writer
chmod 0700 /data/writer

# May `uid` (group writer-agent) list the vault folder and create files in it?
can_edit_vault() {
  setpriv --reuid="$1" --regid=1000 --clear-groups \
    sh -c '[ -r /data/vault ] && [ -w /data/vault ] && [ -x /data/vault ]'
}

# The vault is the user's folder: Writer changes its group to writer-agent and adds group write, on
# the folder itself and on everything in it. The owner and what everyone else may do stay as they
# are, so the user, their sync client and their backup keep their access. Only a new volume (empty
# and still owned by root) has no owner to keep: it becomes writer-host's, 0770.
step="the vault folder could not be prepared"
mkdir -p /data/vault
if [ "$(stat -c %u /data/vault)" = 0 ] && [ -z "$(find /data/vault -mindepth 1 -print -quit)" ]; then
  # a mount may refuse both: what is asked below is only whether the server can write there
  chown writer-host:writer-agent /data/vault 2>/dev/null || true
  chmod 0770 /data/vault 2>/dev/null || true
fi
# A network or read-only mount may refuse the change: that matters only when the server then cannot
# write there.
group_set=1
chgrp -R writer-agent /data/vault 2>/dev/null || group_set=0
chmod -R g+rwX /data/vault 2>/dev/null || group_set=0
if [ "$group_set" = 0 ]; then
  if can_edit_vault 1000 && can_edit_vault 1001; then
    echo "writer-server: the group of some vault files could not be changed; the agent may not be able to edit them" >&2
  else
    refuse "the vault folder is not writable by the server. Mount it read-write and give group 1000 write access to it on the machine Docker runs on"
  fi
fi

# Agent-readable artifacts, outside the 0700 data dir. /data/agents itself is traversable by both
# identities; the agent-owned dirs are 0700 writer-agent, bin is 0775 group writer-agent, skills is
# owned writer-host:writer-agent 0755 (files 0644), and shared, what Writer writes for the agent to
# read and never to change, is writer-host:writer-agent 0750 (files 0640, programs 0750).
step="the agents' folder (/data/agents) could not be prepared"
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
install -d -o writer-host -g writer-agent -m 0750 /data/agents/shared
chown -R writer-host:writer-agent /data/agents/shared
chmod -R u=rwX,g=rX,o= /data/agents/shared
# The agent's own `writer`, for a shell Writer did not start; the launcher Writer gives its agents is
# the host's, in shared/bin (`cli_launcher::folder`). bin belongs to writer-agent, which may have put
# a folder in the link's place: `ln -sfn` would link inside it. `rm -rf` never follows a link.
rm -rf /data/agents/bin/writer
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
set -- \
  --reuid=1001 --regid=1000 --groups 1000 \
  --bounding-set=-all,+setuid,+setgid \
  --inh-caps=+setuid,+setgid \
  --ambient-caps=+setuid,+setgid
# asked first: after the exec nothing is left here to say why
setpriv "$@" sh -c '[ -x /usr/local/bin/writer ]' ||
  refuse "the server could not start as its own user. The container needs the SETUID, SETGID and SETPCAP capabilities"
step="the server could not be started"
exec setpriv "$@" \
  /usr/local/bin/writer serve --vault /data/vault --data-dir /data/writer --listen 0.0.0.0:8443
