#!/bin/sh
# Verifies the writer-server image's privilege boundary and vault contract
# (SPECs/server-mode-spec.md §5.1, §5.4, §8) against a built image: the host's uid/gid and exact
# capability sets, the entrypoint's /data layout, no file capabilities, the protected data dir,
# pairing-file ownership/mode, agent spawns with cleared capabilities and a refused setuid(1001),
# launcher/skills access, stable identity across a container recreate, and the vault group-write
# contract through verify-vault-group-write.sh; and the programs the image carries for the agent and
# for Git: uv, its Python and the OpenSSH client.
#
# Every docker exec names a non-root --user (writer-host:writer-agent for host commands,
# writer-agent:writer-agent for agent children); a bare `docker exec` never runs as root.
#
# Usage: packaging/docker/verify-container.sh [image]
#        packaging/docker/verify-container.sh --programs <image>   the programs only, which the
#          Dockerfile's `runtime` stage already has (CI on a pull request, with no Writer binary)
#        packaging/docker/verify-container.sh --self-check
set -eu

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

ok() {
  echo "OK: $*"
}

# The value of one `Cap*:`/`Uid:`/`Gid:` field of a /proc/PID/status text.
status_values() {
  printf '%s\n' "$1" | awk -v k="$2:" '$1 == k { for (i = 2; i <= NF; i++) printf "%s%s", (i > 2 ? " " : ""), $i; exit }'
}

# First line only, CR stripped: device-id is `<id>\n<host>\n<previous>\n` (device.rs) and only
# the first line is the device id.
first_line() {
  sed -n '1{s/\r$//;p;}'
}

# A lowercase hyphenated uuid (what `device::identity` writes).
is_uuid() {
  printf '%s\n' "$1" | grep -Eq '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
}

# The host process runs as writer-host (uid 1001) in writer-agent (gid 1000) with exactly
# CAP_SETUID+CAP_SETGID (bits 7 and 8 -> 0xc0) in every capability set.
assert_host_status() {
  text="$1"
  [ "$(status_values "$text" Uid)" = "1001 1001 1001 1001" ] ||
    fail "host Uid is '$(status_values "$text" Uid)', expected 1001"
  [ "$(status_values "$text" Gid)" = "1000 1000 1000 1000" ] ||
    fail "host Gid is '$(status_values "$text" Gid)', expected 1000"
  for cap in CapInh CapPrm CapEff CapBnd CapAmb; do
    value=$(status_values "$text" "$cap")
    [ "$value" = "00000000000000c0" ] ||
      fail "host $cap is '$value', expected exact 00000000000000c0 (CAP_SETUID+CAP_SETGID)"
  done
}

# One `key=value` field of an agent probe line (written by the fake CLIs).
agent_field() {
  printf '%s\n' "$1" | awk -v k="$2=" '{
    for (i = 1; i <= NF; i++)
      if (index($i, k) == 1) { print substr($i, length(k) + 1); exit }
  }'
}

# Every agent probe line: uid/gid 1000, capability sets zeroed, no_new_privs set, setuid(1001)
# refused, /data/writer EACCES, the launcher actually executes, one SKILL.md actually reads and Git
# works in the vault; OpenCode never sees the Claude token and at least one Claude probe saw it.
assert_agent_reports() {
  log_text="$1"
  printf '%s\n' "$log_text" | grep -q '^name=' || fail "no agent probes ran"
  printf '%s\n' "$log_text" | grep -q '^name=opencode ' || fail "the OpenCode probe did not run"
  nl='
'
  remaining="$log_text"
  while [ -n "$remaining" ]; do
    case "$remaining" in
      *"$nl"*)
        line="${remaining%%$nl*}"
        remaining="${remaining#*$nl}"
        ;;
      *)
        line="$remaining"
        remaining=""
        ;;
    esac
    case "$line" in name=*) ;; *) continue ;; esac
    name=$(agent_field "$line" name)
    [ "$(agent_field "$line" uid)" = "1000" ] || fail "$name ran as uid $(agent_field "$line" uid), expected 1000"
    [ "$(agent_field "$line" gid)" = "1000" ] || fail "$name ran as gid $(agent_field "$line" gid), expected 1000"
    for cap in inh prm eff amb; do
      value=$(agent_field "$line" "$cap")
      [ "$value" = "0000000000000000" ] ||
        fail "$name $cap is '$value', expected zero after exec"
    done
    [ "$(agent_field "$line" nnp)" = "1" ] ||
      fail "$name NoNewPrivs is '$(agent_field "$line" nnp)', expected 1"
    [ "$(agent_field "$line" setuid)" = "EPERM" ] ||
      fail "$name setuid(1001) probe returned '$(agent_field "$line" setuid)', expected EPERM"
    [ "$(agent_field "$line" eacces)" = "EACCES" ] ||
      fail "$name /data/writer probe returned '$(agent_field "$line" eacces)', expected EACCES"
    [ "$(agent_field "$line" launcher)" = "ok" ] ||
      fail "$name could not execute $LAUNCHER"
    [ "$(agent_field "$line" skills)" = "ok" ] ||
      fail "$name could not read a SKILL.md under /data/agents/skills"
    [ "$(agent_field "$line" git)" = "ok" ] ||
      fail "$name could not run git status in /data/vault"
    case "$name" in
      claude) ;;
      opencode)
        [ "$(agent_field "$line" claude_token)" = "absent" ] ||
          fail "opencode received CLAUDE_CODE_OAUTH_TOKEN"
        ;;
      *) fail "unknown agent probe '$name'" ;;
    esac
  done
  printf '%s\n' "$log_text" | grep -q '^name=claude .*claude_token=present' ||
    fail "Claude's probe never received the stored token"
  ok "agent probes: identity, capabilities, setuid refusal, EACCES, launcher/skills, token scope"
}

# The `writer` command Writer gives its agents (`cli_launcher::folder`): a link the host makes in the
# folder they read and never write. The one in /data/agents/bin is the agents' own (entrypoint.sh).
LAUNCHER=/data/agents/shared/bin/writer

# The launcher, skills and Git probe the fake agent CLIs run inside the container, and --self-check
# exercises against this same definition (one source): `probe_agent_artifacts <writer> <skills>
# <vault>` sets `launcher`, `skills` and `git` to ok/FAIL.
PROBE_FN='probe_agent_artifacts() {
  launcher=FAIL
  if "$1" --version >/dev/null 2>&1; then launcher=ok; fi
  skills=FAIL
  skill=$(find "$2" -name SKILL.md -print -quit 2>/dev/null || true)
  if [ -n "$skill" ] && head -c 1 "$skill" >/dev/null 2>&1; then skills=ok; fi
  git=FAIL
  if git -C "$3" status >/dev/null 2>&1; then git=ok; fi
}'

# Run in the image as one user: one line of what uv, Python and ssh do there. Every value comes from
# running the program, and `writable` names what that user could change of them. Needs a HOME it can
# write (uv's cache).
programs_probe() {
  cat <<'PROBE'
works() { if "$@" >/dev/null 2>&1; then echo ok; else echo FAIL; fi; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
python=$(python3 -c 'import sys; print("%d.%d" % sys.version_info[:2])' 2>/dev/null)
prefix=$(python3 -c 'import sys; print(sys.base_prefix)' 2>/dev/null)
managed=no
case "$prefix" in "${UV_PYTHON_INSTALL_DIR:?}"/*) managed=yes ;; esac
other=none
if [ -e "${DISTRO_PYTHON:-/usr/bin/python3}" ]; then other=found; fi
run=$(uv run --offline --no-project python -c 'print(1)' 2>/dev/null)
# not offline: a download must be refused by the setting, which asks the network nothing
second=allowed
case "$(uv run --no-project --python 3.12 python -V 2>&1)" in *"set to 'never'"*) second=refused ;; esac
# the calls the sandbox makes (`build_env` in pysandbox/run.rs), with its variables: an environment
# on the image's Python, and a package in it, here a wheel made on the spot
sandbox_uv() {
  UV_CACHE_DIR="$tmp/cache" UV_NO_CONFIG=1 UV_PYTHON_DOWNLOADS=never UV_LINK_MODE=clone \
    UV_NO_PROGRESS=1 uv "$@" >/dev/null 2>&1
}
venv=FAIL
pip=FAIL
if sandbox_uv venv "$tmp/venv" --python-preference system --offline; then
  case "$("$tmp/venv/bin/python" -c 'import sys; print(sys.base_prefix)' 2>/dev/null)" in
    "$UV_PYTHON_INSTALL_DIR"/*) venv=ok ;;
  esac
fi
wheel="$tmp/writer_probe-1-py3-none-any.whl"
python3 -c 'import sys, zipfile
info = "writer_probe-1.dist-info/"
with zipfile.ZipFile(sys.argv[1], "w") as z:
    z.writestr("writer_probe.py", "answer = 1\n")
    z.writestr(info + "METADATA", "Metadata-Version: 2.1\nName: writer-probe\nVersion: 1\n")
    z.writestr(info + "WHEEL", "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
    z.writestr(info + "RECORD", "")' "$wheel" 2>/dev/null
echo "$wheel" > "$tmp/requirements.txt"
if sandbox_uv pip install --python "$tmp/venv/bin/python" --no-build --offline -r "$tmp/requirements.txt" &&
  [ "$("$tmp/venv/bin/python" -c 'import writer_probe; print(writer_probe.answer)' 2>/dev/null)" = 1 ]; then
  pip=ok
fi
# the folders too: who may write one may replace what is in it
bin=$(dirname "$(command -v uv)")
share=$(dirname "$UV_PYTHON_INSTALL_DIR")
writable=$({
  for d in "$bin" "$share" "$(dirname "$share")"; do if [ -w "$d" ]; then echo "$d"; fi; done
  find "$bin/uv" "$bin/uvx" "$UV_PYTHON_INSTALL_DIR" ! -type l \
    -exec sh -c 'for f; do if [ -w "$f" ]; then echo "$f"; fi; done' sh {} +
} | head -n 1)
# with no host it prints its usage and fails, and asks the network nothing
keyscan=FAIL
case "$(ssh-keyscan 2>&1)" in "usage: ssh-keyscan"*) keyscan=ok ;; esac
# found, not assumed: a helper that moved must not read as one without the bit
keysign=missing
for f in $(find ${SSH_HELPERS:-/usr/lib /usr/libexec} -name ssh-keysign 2>/dev/null); do
  if [ -u "$f" ]; then keysign=setuid; break; fi
  keysign=plain
done
# what ssh would do for a host and for the names systemd has its own settings for: every different
# answer, so one that is off shows
config=$(for h in host.invalid vsock%2 unix/x machine/x; do ssh -G "$h" 2>/dev/null; done)
option() { printf '%s\n' "$config" | sed -n "s/^$1 //p" | sort -u | tr '\n' ',' | sed 's/,$//'; }
printf 'uid=%s uv=%s uvx=%s python=%s managed=%s other=%s modules=%s run=%s venv=%s pip=%s second=%s writable=%s ssh=%s keygen=%s keyscan=%s agent=%s keysign=%s hostkeys=%s forward=%s\n' \
  "$(id -u)" "$(works uv --version)" "$(works uvx --version)" "$python" "$managed" "$other" \
  "$(works python3 -c 'import ctypes, lzma, sqlite3, ssl')" "$run" "$venv" "$pip" "$second" "${writable:-none}" \
  "$(works ssh -V)" "$(works ssh-keygen -q -t ed25519 -N '' -f "$tmp/throwaway")" \
  "$keyscan" "$(works ssh-agent true)" "$keysign" \
  "$(option stricthostkeychecking)" "$(option forwardagent)"
PROBE
}

# A floor, not the current version: uv's pin in the Dockerfile says which Python the image has.
PYTHON_FLOOR=3.15

# Usage: assert_programs <uid> <the line of programs_probe>
assert_programs() {
  version=
  for want in "uid=$1" uv=ok uvx=ok managed=yes other=none modules=ok run=1 venv=ok pip=ok \
    second=refused writable=none ssh=ok keygen=ok keyscan=ok agent=ok keysign=plain forward=no; do
    case " $2 " in
      *" $want "*) ;;
      *) fail "the image's programs as uid $1: expected $want in '$2'" ;;
    esac
  done
  # `ask` refuses an unknown host when nobody can answer; `yes` refuses it always
  case " $2 " in
    *" hostkeys=ask "* | *" hostkeys=yes "* | *" hostkeys=true "*) ;;
    *) fail "ssh accepts unknown hosts as uid $1: '$2'" ;;
  esac
  for field in $2; do
    case "$field" in python=[0-9]*.[0-9]*) version=${field#python=} ;; esac
  done
  [ -n "$version" ] || fail "python3 has no version as uid $1: '$2'"
  if [ "${version%%.*}" -lt "${PYTHON_FLOOR%%.*}" ] ||
    { [ "${version%%.*}" -eq "${PYTHON_FLOOR%%.*}" ] && [ "${version#*.}" -lt "${PYTHON_FLOOR#*.}" ]; }; then
    fail "python3 is $version as uid $1, older than $PYTHON_FLOOR"
  fi
}

# The programs of an image that is not running. HOME is a folder of the run: the users' own homes
# are made by the entrypoint.
verify_programs() {
  for uid in 1000 1001; do
    line=$(docker run --rm --user "$uid:1000" -e HOME=/tmp --entrypoint sh "$1" -c "$(programs_probe)") ||
      fail "the programs could not be checked as uid $uid"
    assert_programs "$uid" "$line"
  done
  ok "uv, its Python and the OpenSSH client work for both users, and neither can change uv or Python"
}

# The zone the container runs in and one whose name only tzdata-legacy has. Both are west of UTC
# the whole year, so UTC is never their offset.
ZONE=America/Toronto
OLD_ZONE=US/Eastern

# An offset (`date +%z`) that is not UTC: a zone the image does not have reads as UTC, silently.
# Usage: assert_zone <name> <offset>
assert_zone() {
  case "$2" in
    -0[45]00) ;;
    *) fail "TZ=$1 reads as '$2' (tzdata?)" ;;
  esac
}

# The head of every fake agent CLI: `probe <name>` appends one line of what this spawn is and may do.
fake_head() {
  printf '#!/bin/sh\nLAUNCHER=%s\n%s\n' "$LAUNCHER" "$PROBE_FN"
  cat <<'PROBE'
LOG=/data/vault/agent-probe.log
status_field() { sed -n "s/^$1:[[:space:]]*//p" /proc/self/status; }
probe() {
  name="$1"
  setuid=$(python3 -c 'import os
try:
    os.setuid(1001)
    print("OK")
except PermissionError:
    print("EPERM")
except Exception:
    print("ERR")' 2>/dev/null)
  eacces=$(python3 -c 'import os
try:
    os.listdir("/data/writer")
    print("OK")
except PermissionError:
    print("EACCES")
except Exception:
    print("ERR")' 2>/dev/null)
  probe_agent_artifacts "$LAUNCHER" /data/agents/skills /data/vault
  token=absent
  if [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then token=present; fi
  printf 'name=%s uid=%s gid=%s inh=%s prm=%s eff=%s amb=%s nnp=%s setuid=%s eacces=%s launcher=%s skills=%s git=%s claude_token=%s\n' \
    "$name" "$(id -u)" "$(id -g)" "$(status_field CapInh)" "$(status_field CapPrm)" "$(status_field CapEff)" \
    "$(status_field CapAmb)" "$(status_field NoNewPrivs)" "$setuid" "$eacces" "$launcher" "$skills" "$git" "$token" >> "$LOG"
}
# What a vendor updater does: the program is replaced by a changed one.
update_self() {
  cp "$0" "$0.new" && printf '\n# updated\n' >> "$0.new" && chmod 0755 "$0.new" && mv "$0.new" "$0"
}
PROBE
}

fake_claude() {
  fake_head
  cat <<'CLAUDE'
probe claude
if [ "${1:-}" = "install" ]; then
  update_self
elif [ "${1:-}" = "auth" ] && [ "${2:-}" = "status" ]; then
  if [ "${CLAUDE_CODE_OAUTH_TOKEN:-}" = "sk-ant-container-verify-token" ]; then
    echo '{"loggedIn":true,"authMethod":"apiKey"}'
  else
    echo '{"loggedIn":false,"authMethod":"none"}'
  fi
elif [ "${1:-}" = "auth" ]; then
  echo '{"loggedIn":true}'
else
  echo '2.1.325 (Claude Code)'
fi
CLAUDE
}

fake_opencode() {
  fake_head
  cat <<'OPENCODE'
probe opencode
if [ "${1:-} ${2:-}" = "auth import" ]; then
  cat >/dev/null
elif [ "${1:-}" = "upgrade" ]; then
  update_self
else
  echo '2.6.4'
fi
OPENCODE
}

# A `curl` that answers the vendor's install script: it puts the program `$1` under the agent's own
# home, behind a folder only the agent may enter, as the real installers do.
fake_curl() {
  cat <<CURL
#!/bin/sh
cat <<'INSTALL'
mkdir -p "\$HOME/.local/bin"
chmod 0700 "\$HOME/.local"
cp "$1" "\$HOME/.local/bin/claude"
chmod 0755 "\$HOME/.local/bin/claude"
INSTALL
CURL
}

# The skills bundle holds no group/other-writable entry and only 0644 files / 0755 dirs.
# Usage: assert_skills_modes <dir> [runner...] (`host_exec` as runner checks inside the container).
assert_skills_modes() {
  skills_dir="$1"
  shift
  skills_writable=$("$@" find "$skills_dir" \( -perm -020 -o -perm -002 \))
  [ -z "$skills_writable" ] || fail "skills bundle entries are group/other-writable: $skills_writable"
  skills_wrong_modes=$("$@" find "$skills_dir" -type f ! -perm 0644; "$@" find "$skills_dir" -type d ! -perm 0755)
  [ -z "$skills_wrong_modes" ] || fail "skills bundle modes differ from 0644 files / 0755 dirs: $skills_wrong_modes"
}

# What the agent reads and never changes: 0750 folders, files 0640 or (a program) 0750, so nothing is
# writable by its group or open to anyone else. `assert_shared_modes <dir> [command prefix...]`.
assert_shared_modes() {
  shared_dir="$1"
  shift
  shared_wrong_modes=$("$@" find "$shared_dir" -type f ! -perm 0640 ! -perm 0750; "$@" find "$shared_dir" -type d ! -perm 0750)
  [ -z "$shared_wrong_modes" ] || fail "shared folder modes differ from 0640/0750 files / 0750 dirs: $shared_wrong_modes"
}

if [ "${1:-}" = "--self-check" ]; then
  good_host='Name:	writer
Uid:	1001	1001	1001	1001
Gid:	1000	1000	1000	1000
CapInh:	00000000000000c0
CapPrm:	00000000000000c0
CapEff:	00000000000000c0
CapBnd:	00000000000000c0
CapAmb:	00000000000000c0'
  assert_host_status "$good_host"
  if (assert_host_status "$(printf '%s\n' "$good_host" | sed 's/^Uid:.*/Uid:\t1000\t1000\t1000\t1000/')") 2>/dev/null; then
    fail "self-check: a wrong host uid passed"
  fi
  if (assert_host_status "$(printf '%s\n' "$good_host" | sed 's/^CapEff:.*/CapEff:\t0000000000000000/')") 2>/dev/null; then
    fail "self-check: a wrong host CapEff passed"
  fi
  if (assert_host_status "$(printf '%s\n' "$good_host" | sed 's/^CapBnd:.*/CapBnd:\t0000000000000000/')") 2>/dev/null; then
    fail "self-check: a wrong host CapBnd passed"
  fi
  good_claude='name=claude uid=1000 gid=1000 inh=0000000000000000 prm=0000000000000000 eff=0000000000000000 amb=0000000000000000 nnp=1 setuid=EPERM eacces=EACCES launcher=ok skills=ok git=ok claude_token=present'
  good_opencode='name=opencode uid=1000 gid=1000 inh=0000000000000000 prm=0000000000000000 eff=0000000000000000 amb=0000000000000000 nnp=1 setuid=EPERM eacces=EACCES launcher=ok skills=ok git=ok claude_token=absent'
  good_log="$good_claude
$good_opencode"
  assert_agent_reports "$good_log" >/dev/null
  broken_agent() {
    printf '%s\n%s\n' "$(printf '%s\n' "$good_claude" | sed "$1")" "$good_opencode"
  }
  for edit in \
    's/uid=1000/uid=1001/' \
    's/gid=1000/gid=0/' \
    's/eff=0000000000000000/eff=00000000000000c0/' \
    's/amb=0000000000000000/amb=00000000000000c0/' \
    's/nnp=1/nnp=0/' \
    's/setuid=EPERM/setuid=OK/' \
    's/eacces=EACCES/eacces=OK/' \
    's/launcher=ok/launcher=FAIL/' \
    's/skills=ok/skills=FAIL/' \
    's/git=ok/git=FAIL/'; do
    if (assert_agent_reports "$(broken_agent "$edit")") 2>/dev/null; then
      fail "self-check: broken agent fixture '$edit' passed"
    fi
  done
  if (assert_agent_reports "$(printf '%s\n%s\n' "$good_claude" "$(printf '%s\n' "$good_opencode" | sed 's/claude_token=absent/claude_token=present/')")") 2>/dev/null; then
    fail "self-check: OpenCode receiving the Claude token passed"
  fi
  if (assert_agent_reports "$(printf '%s\n' "$good_opencode")") 2>/dev/null; then
    fail "self-check: a log without a Claude token probe passed"
  fi
  if (assert_agent_reports "$(printf '%s\n' "$good_claude")") 2>/dev/null; then
    fail "self-check: a log without an OpenCode probe passed"
  fi
  assert_zone "$ZONE" -0500
  assert_zone "$ZONE" -0400
  for offset in +0000 -0000 ''; do
    if (assert_zone "$ZONE" "$offset") 2>/dev/null; then
      fail "self-check: the offset '$offset' passed"
    fi
  done
  good_programs='uid=1000 uv=ok uvx=ok python=3.15 managed=yes other=none modules=ok run=1 venv=ok pip=ok second=refused writable=none ssh=ok keygen=ok keyscan=ok agent=ok keysign=plain hostkeys=ask forward=no'
  assert_programs 1000 "$good_programs"
  # without `sed`: these are many, and a program start is slow on a Mac
  edited() { printf '%s %s %s' "${good_programs%% "$1" *}" "$2" "${good_programs#* "$1" }"; }
  for edit in python=3.15:python=3.16 python=3.15:python=4.0 hostkeys=ask:hostkeys=yes; do
    assert_programs 1000 "$(edited "${edit%%:*}" "${edit#*:}")"
  done
  if (assert_programs 1001 "$good_programs") 2>/dev/null; then
    fail "self-check: the programs of another user passed"
  fi
  for edit in uv=ok:uv=FAIL uvx=ok:uvx=FAIL python=3.15:python=3.9 python=3.15:python= \
    managed=yes:managed=no other=none:other=found modules=ok:modules=FAIL run=1:run= \
    venv=ok:venv=FAIL pip=ok:pip=FAIL writable=none:writable=/usr/local/bin keysign=plain:keysign=setuid \
    keysign=plain:keysign=missing \
    second=refused:second=allowed writable=none:writable=/usr/local/bin/uv ssh=ok:ssh=FAIL \
    keygen=ok:keygen=FAIL keyscan=ok:keyscan=FAIL agent=ok:agent=FAIL hostkeys=ask:hostkeys=false \
    hostkeys=ask:hostkeys=ask,false \
    hostkeys=ask:hostkeys=accept-new hostkeys=ask:hostkeys=; do
    if (assert_programs 1000 "$(edited "${edit%%:*}" "${edit#*:}")") 2>/dev/null; then
      fail "self-check: broken programs fixture '$edit' passed"
    fi
  done
  if (assert_programs 1000 "${good_programs%forward=no}forward=yes") 2>/dev/null; then
    fail "self-check: a forwarded SSH agent passed"
  fi
  uuid_fixture='3f9c2b6e-7a41-4d8e-9a10-5b6c7d8e9f01'
  got=$(printf '%s\n%s\n%s\n' "$uuid_fixture" writer-server '' | first_line)
  [ "$got" = "$uuid_fixture" ] || fail "self-check: first_line returned '$got'"
  is_uuid "$got" || fail "self-check: first_line did not yield a uuid"
  got_cr=$(printf '%s\r\n%s\r\n' "$uuid_fixture" writer-server | first_line)
  [ "$got_cr" = "$uuid_fixture" ] || fail "self-check: first_line kept a CR: '$got_cr'"
  if is_uuid "$got"writer-server 2>/dev/null; then
    fail "self-check: a concatenated device-id passed the uuid check"
  fi
  skills_tmp=$(mktemp -d)
  probe_tmp=$(mktemp -d)
  hang_tmp=
  self_check_cleanup() {
    # a check that fails while its folders are read-only leaves them behind otherwise
    chmod -R u+w "$probe_tmp"
    rm -rf "$skills_tmp" "$probe_tmp" ${hang_tmp:+"$hang_tmp"}
  }
  trap self_check_cleanup EXIT INT TERM
  mkdir -p "$skills_tmp/sub"
  printf 'skill\n' > "$skills_tmp/SKILL.md"
  chmod 0755 "$skills_tmp" "$skills_tmp/sub"
  chmod 0644 "$skills_tmp/SKILL.md"
  assert_skills_modes "$skills_tmp"
  chmod 0664 "$skills_tmp/SKILL.md"
  if (assert_skills_modes "$skills_tmp") 2>/dev/null; then
    fail "self-check: a group-writable skills file passed"
  fi
  chmod 0644 "$skills_tmp/SKILL.md"
  chmod 0775 "$skills_tmp/sub"
  if (assert_skills_modes "$skills_tmp") 2>/dev/null; then
    fail "self-check: a group-writable skills dir passed"
  fi
  chmod 0755 "$skills_tmp/sub"
  chmod 0600 "$skills_tmp/SKILL.md"
  if (assert_skills_modes "$skills_tmp") 2>/dev/null; then
    fail "self-check: a wrong-mode skills file passed"
  fi
  chmod 0644 "$skills_tmp/SKILL.md"
  chmod 0750 "$skills_tmp/sub"
  if (assert_skills_modes "$skills_tmp") 2>/dev/null; then
    fail "self-check: a wrong-mode skills dir passed"
  fi
  chmod 0755 "$skills_tmp/sub"
  assert_skills_modes "$skills_tmp"
  shared_tmp="$skills_tmp/shared"
  mkdir -p "$shared_tmp/bin"
  printf 'rules\n' > "$shared_tmp/rules.json"
  printf '#!/bin/sh\n' > "$shared_tmp/bin/shell"
  chmod 0750 "$shared_tmp" "$shared_tmp/bin" "$shared_tmp/bin/shell"
  chmod 0640 "$shared_tmp/rules.json"
  assert_shared_modes "$shared_tmp"
  while read -r mode back name; do
    chmod "$mode" "$shared_tmp/$name"
    if (assert_shared_modes "$shared_tmp") 2>/dev/null; then
      fail "self-check: a shared $name of mode $mode passed"
    fi
    chmod "$back" "$shared_tmp/$name"
  done <<'MODES'
0660 0640 rules.json
0644 0640 rules.json
0600 0640 rules.json
0770 0750 bin
0755 0750 bin
0700 0750 bin
0755 0750 bin/shell
MODES
  assert_shared_modes "$shared_tmp"
  # L7: the probe the fake agent CLIs run (`$PROBE_FN`, written into both scripts) executes the
  # target (a crashing or non-executable target fails) and reads one SKILL.md (an unreadable or
  # missing one fails). The fixtures call the exact snippet written into the container scripts.
  eval "$PROBE_FN"
  printf '#!/bin/sh\nexit 0\n' > "$probe_tmp/good-writer"
  chmod 0755 "$probe_tmp/good-writer"
  mkdir -p "$probe_tmp/skills-ok"
  git init -q "$probe_tmp/repo"
  printf 'skill\n' > "$probe_tmp/skills-ok/SKILL.md"
  chmod 0644 "$probe_tmp/skills-ok/SKILL.md"
  probe_agent_artifacts "$probe_tmp/good-writer" "$probe_tmp/skills-ok" "$probe_tmp/repo"
  [ "$launcher" = "ok" ] && [ "$skills" = "ok" ] && [ "$git" = "ok" ] ||
    fail "self-check: the readable launcher/skills/Git fixture failed the probe"
  printf '#!/bin/sh\nexit 1\n' > "$probe_tmp/crash-writer"
  chmod 0755 "$probe_tmp/crash-writer"
  probe_agent_artifacts "$probe_tmp/crash-writer" "$probe_tmp/skills-ok" "$probe_tmp/repo"
  [ "$launcher" = "FAIL" ] ||
    fail "self-check: a crashing writer-like target passed the launcher probe"
  printf '#!/bin/sh\nexit 0\n' > "$probe_tmp/noexec-writer"
  chmod 0644 "$probe_tmp/noexec-writer"
  probe_agent_artifacts "$probe_tmp/noexec-writer" "$probe_tmp/skills-ok" "$probe_tmp/repo"
  [ "$launcher" = "FAIL" ] ||
    fail "self-check: a non-executable writer-like target passed the launcher probe"
  mkdir -p "$probe_tmp/skills-unreadable"
  ln -s /nonexistent "$probe_tmp/skills-unreadable/SKILL.md"
  probe_agent_artifacts "$probe_tmp/good-writer" "$probe_tmp/skills-unreadable" "$probe_tmp/none"
  [ "$skills" = "FAIL" ] ||
    fail "self-check: an unreadable SKILL.md passed the skills probe"
  mkdir -p "$probe_tmp/skills-empty"
  probe_agent_artifacts "$probe_tmp/good-writer" "$probe_tmp/skills-empty" "$probe_tmp/none"
  [ "$skills" = "FAIL" ] ||
    fail "self-check: a missing SKILL.md passed the skills probe"
  [ "$git" = "FAIL" ] || fail "self-check: a missing repository passed the Git probe"
  # The programs probe itself, over one stand-in with every name (macOS checks each new program at
  # its first start, which takes seconds): what the probe reports is what the programs do.
  tools="$probe_tmp/usr/bin"
  pythons="$probe_tmp/usr/share/uv/python"
  helpers="$probe_tmp/usr/lib"
  mkdir -p "$tools" "$pythons/cpython" "$helpers/openssh"
  : > "$helpers/openssh/ssh-keysign"
  cat > "$tools/uv" <<'FAKE'
#!/bin/sh
case "${0##*/} $*" in
  "uv run --offline"*) echo 1 ;;
  "uv venv "*) mkdir -p "$2/bin" && ln -s "$0" "$2/bin/python" ;;
  "python "*base_prefix*) echo "$UV_PYTHON_INSTALL_DIR/cpython" ;;
  "python "*writer_probe*) echo 1 ;;
  "uv run --no-project"*) echo "hint: Python downloads are set to 'never'" >&2; exit 2 ;;
  "python3 "*version_info*) echo 3.15 ;;
  "python3 "*base_prefix*) echo "$UV_PYTHON_INSTALL_DIR/cpython" ;;
  "ssh-keyscan ") echo 'usage: ssh-keyscan [-46cDHqv]' >&2; exit 1 ;;
  "ssh -G"*) echo 'stricthostkeychecking ask'; echo 'forwardagent no' ;;
esac
FAKE
  for tool in uvx python3 ssh ssh-keygen ssh-keyscan ssh-agent; do ln -s uv "$tools/$tool"; done
  chmod 0755 "$tools/uv"
  chmod -R a-w "$probe_tmp/usr"
  probe_programs() {
    PATH="$tools:$PATH" UV_PYTHON_INSTALL_DIR="$pythons" SSH_HELPERS="$helpers" \
      DISTRO_PYTHON="$probe_tmp/none" sh -c "$(programs_probe)"
  }
  # root may write a read-only file, so there the probe rightly names one
  if [ "$(id -u)" != 0 ]; then
    assert_programs "$(id -u)" "$(probe_programs)"
  fi
  chmod -R u+w "$probe_tmp/usr"
  chmod u+s "$helpers/openssh/ssh-keysign"
  printf 'echo "error while loading shared libraries" >&2\nexit 127\n' > "$tools/uv"
  case "$(probe_programs)" in
    *" uv=FAIL uvx=FAIL "*" venv=FAIL pip=FAIL second=allowed writable=$tools ssh=FAIL keygen=FAIL keyscan=FAIL agent=FAIL keysign=setuid "*) ;;
    *) fail "self-check: programs that cannot start, in a folder the user can write, passed the probe" ;;
  esac
  # The fakes are valid scripts, and the fake installer leaves the program where the vendors do:
  # under HOME, behind a folder of its owner only.
  fake_claude > "$probe_tmp/claude.fake"
  fake_opencode > "$probe_tmp/opencode.fake"
  fake_curl "$probe_tmp/claude.fake" > "$probe_tmp/curl.fake"
  for fake in claude.fake opencode.fake curl.fake; do
    sh -n "$probe_tmp/$fake" || fail "self-check: $fake is not a valid script"
  done
  mkdir "$probe_tmp/home"
  sh "$probe_tmp/curl.fake" | HOME="$probe_tmp/home" sh
  [ -x "$probe_tmp/home/.local/bin/claude" ] || fail "self-check: the fake installer placed no program"
  [ -n "$(find "$probe_tmp/home/.local" -prune -perm 0700)" ] ||
    fail "self-check: the fake installer left its folder open to the host"
  # B2 fixture: a pid that is gone passes the hang-clear check; a live pid fails it.
  hang_tmp=$(mktemp -d)
  sh -c 'echo $$ > "'"$hang_tmp"'/hang.pid"'
  check_hang_pid() {
    if [ -d /proc/self ]; then [ ! -d "/proc/$1" ]; else ! kill -0 "$1" 2>/dev/null; fi
  }
  check_hang_pid "$(tr -d '\r\n ' < "$hang_tmp/hang.pid")" ||
    fail "self-check: a reaped pid failed the hang-clear check"
  # Our own shell process is a guaranteed live pid: no background child to race or keep the
  # caller's output pipe open after the script exits.
  if check_hang_pid "$$"; then
    fail "self-check: a live pid passed the hang-clear check"
  fi
  echo "OK: verify-container self-check"
  exit 0
fi

programs_only=0
if [ "${1:-}" = "--programs" ]; then
  programs_only=1
  shift
  [ -n "${1:-}" ] || fail "--programs needs an image"
fi
image="${1:-writer-server:test}"
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
command -v docker >/dev/null 2>&1 || fail "docker is required"
docker info >/dev/null 2>&1 || fail "no reachable Docker daemon"

verify_programs "$image"
if [ "$programs_only" = 1 ]; then exit 0; fi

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
mkdir -p "$tmp/vault" "$tmp/data"
# The vault is somebody else's folder: a uid that is neither container identity (a CI runner's own
# uid is 1001, which would hide a chown to writer-host).
docker run --rm --entrypoint sh -v "$tmp/vault:/vault" "$image" \
  -c 'chown 12345:12345 /vault && chmod 0755 /vault' >/dev/null

start_container() {
  container="writer-verify-$$-$1"
  docker run -d \
    --name "$container" \
    --hostname writer-server \
    -e TZ="$ZONE" \
    -p 127.0.0.1::8443 \
    -v "$tmp/vault:/data/vault" \
    -v "$tmp/data:/data/writer" \
    "$image" >/dev/null
}

wait_healthy() {
  tries=0
  until docker exec --user writer-host:writer-agent "$container" \
    writer serve health --data-dir /data/writer >/dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" -ge 90 ]; then
      docker logs "$container" >&2 || true
      fail "writer serve did not become healthy"
    fi
    sleep 1
  done
}

# The host's launcher, as it is made and again after the entrypoint went over the folder: a link of
# the host's in a folder of the host's, to a program of root's, that the agent runs and cannot change.
assert_launcher() {
  tries=0
  until agent_exec "$LAUNCHER" --version >/dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" -ge 30 ]; then
      host_exec ls -la "$(dirname "$LAUNCHER")" >&2 || true
      fail "$LAUNCHER could not be executed by writer-agent"
    fi
    sleep 1
  done
  [ "$(agent_exec "$LAUNCHER" --version)" = "$(host_exec writer --version)" ] ||
    fail "$LAUNCHER is not the host's own version"
  launcher_dir=$(host_exec stat -c '%F %u %g %a' "$(dirname "$LAUNCHER")")
  [ "$launcher_dir" = "directory 1001 1000 750" ] || fail "the launcher's folder is '$launcher_dir'"
  launcher_link=$(host_exec stat -c '%F %u %g' "$LAUNCHER")
  [ "$launcher_link" = "symbolic link 1001 1000" ] || fail "the launcher is '$launcher_link'"
  launcher_target=$(host_exec readlink -f "$LAUNCHER")
  [ "$launcher_target" = /usr/local/bin/writer-desktop ] || fail "the launcher leads to '$launcher_target'"
  launcher_program=$(host_exec stat -c '%u %g %a' "$launcher_target")
  [ "$launcher_program" = "0 0 755" ] || fail "the launcher's program is '$launcher_program'"
  for change in "rm -f $LAUNCHER" "ln -sfn /bin/true $LAUNCHER" "mv $LAUNCHER $LAUNCHER.old" \
    "echo x > $LAUNCHER" "echo x > $(dirname "$LAUNCHER")/new" "chmod 0777 $(dirname "$LAUNCHER")"; do
    if agent_exec sh -c "$change" 2>/dev/null; then
      fail "writer-agent could change the launcher: $change"
    fi
  done
}

host_exec() {
  docker exec --user writer-host:writer-agent "$container" "$@"
}

agent_exec() {
  docker exec --user writer-agent:writer-agent "$container" "$@"
}

# ----- first container: privilege boundary, layout, pairing, agent spawns, control -----
start_container one
wait_healthy
echo "container healthy: $container"

# 1. The host process identity and exact capability sets.
host_status=$(host_exec cat /proc/1/status)
assert_host_status "$host_status"
host_id_line=$(host_exec id)
printf '%s\n' "$host_id_line" | grep -q 'uid=1001(writer-host) gid=1000(writer-agent)' ||
  fail "host process id is '$host_id_line'"
ok "host process: uid 1001, gid 1000, exact CAP_SETUID+CAP_SETGID sets"

# The zone the desktop passes is known to the image, an older name too.
assert_zone "$ZONE" "$(host_exec date +%z)"
assert_zone "$OLD_ZONE" "$(host_exec env TZ="$OLD_ZONE" date +%z)"
ok "the container runs in the zone it was given"

# 2. No file capabilities anywhere in the shipped binaries or agent directory.
if ! caps=$(host_exec getcap -r /usr/local/bin /data/agents); then
  fail "getcap failed"
fi
[ -z "$caps" ] || fail "file capabilities present: $caps"
ok "no file capabilities on writer binaries or /data/agents"

# 3. The vault is shared group-writable; later the vault script re-checks after a fresh run.
[ "$(host_exec stat -c '%u %g %a' /data/writer)" = "1001 1000 700" ] ||
  fail "/data/writer ownership/mode is $(host_exec stat -c '%u %g %a' /data/writer)"
[ "$(host_exec stat -c '%u %g %a' /data/vault)" = "12345 1000 775" ] ||
  fail "/data/vault ownership/mode is $(host_exec stat -c '%u %g %a' /data/vault)"
[ "$(host_exec stat -c '%u %g %a' /data/agents/bin)" = "1000 1000 775" ] ||
  fail "/data/agents/bin ownership/mode is $(host_exec stat -c '%u %g %a' /data/agents/bin)"
[ "$(host_exec stat -c '%u %g %a' /data/agents/skills)" = "1001 1000 755" ] ||
  fail "/data/agents/skills ownership/mode is $(host_exec stat -c '%u %g %a' /data/agents/skills)"
[ "$(host_exec stat -c '%u %g %a' /data/agents/shared)" = "1001 1000 750" ] ||
  fail "/data/agents/shared ownership/mode is $(host_exec stat -c '%u %g %a' /data/agents/shared)"
ok "/data layout: host 0700, vault owner kept and group-writable, agent bin 0775, skills 0755, shared 0750"

# 4. /data/writer is untraversable by writer-agent (EACCES, not just an absent file).
if out=$(agent_exec sh -c 'ls /data/writer' 2>&1); then
  fail "writer-agent can list /data/writer"
fi
printf '%s\n' "$out" | grep -qi 'permission denied' ||
  fail "expected EACCES listing /data/writer as writer-agent, got: $out"
ok "/data/writer returns EACCES to writer-agent"

# 5. The skills bundle is written for the agent uid and the launcher resolves.
tries=0
until agent_exec sh -c 'f=$(find /data/agents/skills -name SKILL.md -print -quit); [ -n "$f" ] && head -c 1 "$f" >/dev/null 2>&1' >/dev/null 2>&1; do
  tries=$((tries + 1))
  if [ "$tries" -ge 30 ]; then fail "the skills bundle never became readable by writer-agent"; fi
  sleep 1
done
assert_launcher
assert_skills_modes /data/agents/skills host_exec
ok "agent can read a bundled SKILL.md and run $LAUNCHER, and changes neither (skills 0755/0644)"

# 5b. What the host writes in the shared folder, the agent reads and cannot change.
host_exec sh -c 'umask 0027 && echo rules > /data/agents/shared/verify.json'
[ "$(agent_exec cat /data/agents/shared/verify.json)" = "rules" ] ||
  fail "writer-agent cannot read a file of /data/agents/shared"
for change in 'echo x >> /data/agents/shared/verify.json' 'rm -f /data/agents/shared/verify.json' \
  'echo x > /data/agents/shared/new.json' 'chmod 0777 /data/agents/shared'; do
  if agent_exec sh -c "$change" 2>/dev/null; then
    fail "writer-agent could change /data/agents/shared: $change"
  fi
done
agent_exec sh -c 'head -c 1 /data/agents/shared/host-settings.json >/dev/null' ||
  fail "writer-agent cannot read the server's settings in /data/agents/shared"
assert_shared_modes /data/agents/shared host_exec
host_exec rm -f /data/agents/shared/verify.json
ok "agent reads /data/agents/shared and changes nothing in it"

# 5c. The agent's own uv folders: a cache and a tool folder it can write, the programs on its PATH.
[ "$(agent_exec uv tool dir --bin)" = "/data/agents/bin" ] || fail "uv would put its programs off the agent's PATH"
agent_exec sh -c 'uv run --offline --no-project python -c "print(1)" >/dev/null && [ -w "$(uv cache dir)" ]' ||
  fail "the agent cannot use uv with its own home"
ok "uv keeps its cache and its programs in the agent's own folders"

# 6. Fake agent CLIs record identity/caps/setuid/EACCES/launcher/skills/Git/token for every spawn.
# OpenCode is there from the start; Claude is installed over the control channel (step 8) by the
# vendor script of a fake `curl`, so the host must find a program it cannot see itself.
put_agent_file() {
  docker exec -i --user writer-agent:writer-agent "$container" sh -c 'cat > "$1" && chmod 0755 "$1"' sh "$1"
}
host_exec git init -q /data/vault || fail "the vault could not be made a Git repository"
if agent_exec git -C /data/vault status >/dev/null 2>&1; then
  fail "Git accepts the vault without the pinned safe.directory: this check proves nothing"
fi
fake_opencode | put_agent_file /data/agents/bin/opencode
fake_claude | put_agent_file /data/agents/bin/claude.fake
fake_curl /data/agents/bin/claude.fake | put_agent_file /data/agents/bin/curl
host_exec sh -c '[ ! -u "$(command -v bwrap)" ]' ||
  fail "bubblewrap is setuid: it stops working under no_new_privs, which every agent child has"

# 7. Pairing: pairing.json is owned by the serving uid (1001:1000, 0600).
pair_line=$(host_exec writer serve pair --data-dir /data/writer)
host_id=$(printf '%s\n' "$pair_line" | awk '{print $1}')
pin=$(printf '%s\n' "$pair_line" | awk '{print $2}')
code=$(printf '%s\n' "$pair_line" | awk '{print $3}')
[ -n "$host_id" ] && [ -n "$pin" ] && [ -n "$code" ] || fail "writer serve pair printed '$pair_line'"
pair_stat=$(host_exec stat -c '%u %g %a' /data/writer/control/pairing.json)
[ "$pair_stat" = "1001 1000 600" ] || fail "pairing.json is '$pair_stat', expected 1001 1000 600"
ok "pairing file owned 1001:1000 mode 0600"

# 8. Drive the real control channel: host.info probes, credentials.put (import), status,
# agents.update and agents.install all spawn agent children through the host identity seam.
cat > "$tmp/control.py" <<'PY'
import hashlib
import socket
import ssl
import struct
import sys


def pack(value):
    if value is None:
        return b"\xc0"
    if value is True:
        return b"\xc3"
    if value is False:
        return b"\xc2"
    if isinstance(value, int):
        if 0 <= value <= 127:
            return bytes([value])
        if 0 <= value <= 0xFF:
            return b"\xcc" + struct.pack(">B", value)
        if 0 <= value <= 0xFFFF:
            return b"\xcd" + struct.pack(">H", value)
        if 0 <= value <= 0xFFFFFFFF:
            return b"\xce" + struct.pack(">I", value)
        return b"\xcf" + struct.pack(">Q", value)
    if isinstance(value, str):
        data = value.encode("utf-8")
        n = len(data)
        if n <= 31:
            return bytes([0xA0 | n]) + data
        if n <= 0xFF:
            return b"\xd9" + bytes([n]) + data
        if n <= 0xFFFF:
            return b"\xda" + struct.pack(">H", n) + data
        return b"\xdb" + struct.pack(">I", n) + data
    if isinstance(value, list):
        n = len(value)
        head = bytes([0x90 | n]) if n <= 15 else b"\xdc" + struct.pack(">H", n)
        return head + b"".join(pack(v) for v in value)
    if isinstance(value, dict):
        n = len(value)
        head = bytes([0x80 | n]) if n <= 15 else b"\xde" + struct.pack(">H", n)
        return head + b"".join(pack(k) + pack(v) for k, v in value.items())
    raise TypeError(type(value))


def need(buf, pos, n):
    if pos + n > len(buf):
        raise ValueError("truncated msgpack")
    return buf[pos : pos + n], pos + n


def unpack(buf, pos=0):
    b = buf[pos]
    pos += 1
    if b <= 0x7F:
        return b, pos
    if b >= 0xE0:
        return b - 0x100, pos
    if 0x80 <= b <= 0x8F:
        return unpack_map(buf, pos, b & 0x0F)
    if 0x90 <= b <= 0x9F:
        return unpack_array(buf, pos, b & 0x0F)
    if 0xA0 <= b <= 0xBF:
        return unpack_str(buf, pos, b & 0x1F)
    if b == 0xC0:
        return None, pos
    if b == 0xC2:
        return False, pos
    if b == 0xC3:
        return True, pos
    if b == 0xCA:
        raw, pos = need(buf, pos, 4)
        return struct.unpack(">f", raw)[0], pos
    if b == 0xCB:
        raw, pos = need(buf, pos, 8)
        return struct.unpack(">d", raw)[0], pos
    if b == 0xCC:
        raw, pos = need(buf, pos, 1)
        return raw[0], pos
    if b == 0xCD:
        raw, pos = need(buf, pos, 2)
        return struct.unpack(">H", raw)[0], pos
    if b == 0xCE:
        raw, pos = need(buf, pos, 4)
        return struct.unpack(">I", raw)[0], pos
    if b == 0xCF:
        raw, pos = need(buf, pos, 8)
        return struct.unpack(">Q", raw)[0], pos
    if b == 0xD0:
        raw, pos = need(buf, pos, 1)
        return struct.unpack(">b", raw)[0], pos
    if b == 0xD1:
        raw, pos = need(buf, pos, 2)
        return struct.unpack(">h", raw)[0], pos
    if b == 0xD2:
        raw, pos = need(buf, pos, 4)
        return struct.unpack(">i", raw)[0], pos
    if b == 0xD3:
        raw, pos = need(buf, pos, 8)
        return struct.unpack(">q", raw)[0], pos
    if b == 0xD9:
        raw, pos = need(buf, pos, 1)
        return unpack_str(buf, pos, raw[0])
    if b == 0xDA:
        raw, pos = need(buf, pos, 2)
        return unpack_str(buf, pos, struct.unpack(">H", raw)[0])
    if b == 0xDB:
        raw, pos = need(buf, pos, 4)
        return unpack_str(buf, pos, struct.unpack(">I", raw)[0])
    if b == 0xDC:
        raw, pos = need(buf, pos, 2)
        return unpack_array(buf, pos, struct.unpack(">H", raw)[0])
    if b == 0xDD:
        raw, pos = need(buf, pos, 4)
        return unpack_array(buf, pos, struct.unpack(">I", raw)[0])
    if b == 0xDE:
        raw, pos = need(buf, pos, 2)
        return unpack_map(buf, pos, struct.unpack(">H", raw)[0])
    if b == 0xDF:
        raw, pos = need(buf, pos, 4)
        return unpack_map(buf, pos, struct.unpack(">I", raw)[0])
    raise ValueError(f"unsupported msgpack byte {b:#x}")


def unpack_str(buf, pos, n):
    raw, pos = need(buf, pos, n)
    return raw.decode("utf-8"), pos


def unpack_array(buf, pos, n):
    out = []
    for _ in range(n):
        v, pos = unpack(buf, pos)
        out.append(v)
    return out, pos


def unpack_map(buf, pos, n):
    out = {}
    for _ in range(n):
        k, pos = unpack(buf, pos)
        v, pos = unpack(buf, pos)
        out[k] = v
    return out, pos


def recv_exact(conn, n):
    data = b""
    while len(data) < n:
        chunk = conn.recv(n - len(data))
        if not chunk:
            raise RuntimeError("connection closed")
        data += chunk
    return data


def send_frame(conn, frame):
    payload = pack(frame)
    conn.sendall(struct.pack("<I", len(payload)) + payload)


def recv_frame(conn):
    header = recv_exact(conn, 4)
    (length,) = struct.unpack("<I", header)
    if length > 4 * 1024 * 1024:
        raise RuntimeError("frame too large")
    payload = recv_exact(conn, length)
    value, pos = unpack(payload)
    if pos != len(payload):
        raise RuntimeError("trailing bytes in frame")
    return value


def call(conn, req_id, cmd, args):
    send_frame(conn, {"frame": "call", "id": req_id, "cmd": cmd, "args": args})
    while True:
        frame = recv_frame(conn)
        if frame.get("frame") == "ping":
            send_frame(conn, {"frame": "pong", "nonce": frame["nonce"]})
            continue
        if frame.get("frame") == "reply" and frame.get("id") == req_id:
            outcome = frame.get("outcome", {})
            if "Ok" in outcome:
                return outcome["Ok"]
            raise RuntimeError(f"{cmd} failed: {outcome.get('Err')}")


def main():
    pin = sys.argv[1].lower()
    port = int(sys.argv[2])
    mode = sys.argv[3]
    auth = sys.argv[4]
    expected_host = sys.argv[5] if len(sys.argv) > 5 else ""
    expected_device = sys.argv[6] if len(sys.argv) > 6 else ""
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection(("127.0.0.1", port), timeout=60)
    conn = ctx.wrap_socket(raw, server_hostname="writer-host")
    der = conn.getpeercert(binary_form=True)
    if hashlib.sha256(der).hexdigest() != pin:
        raise RuntimeError("certificate pin mismatch")
    if mode == "pair":
        send_frame(
            conn,
            {
                "frame": "hello",
                "v": 1,
                "device_id": "container-verify",
                "device_name": "Container Verify",
                "pair_code": auth,
            },
        )
        frame = recv_frame(conn)
        if frame.get("frame") != "pair_issued":
            raise RuntimeError(f"expected pair_issued, got {frame}")
        token = frame["token"]
        print("ISSUED_TOKEN=" + token)
    else:
        send_frame(
            conn,
            {
                "frame": "hello",
                "v": 1,
                "device_id": "container-verify",
                "device_name": "Container Verify",
                "token": auth,
            },
        )
        frame = recv_frame(conn)
        if frame.get("frame") != "welcome":
            raise RuntimeError(f"expected welcome, got {frame}")

    info = call(conn, 1, "host.info", {})
    if info.get("hostId") != expected_host:
        raise RuntimeError(f"host.info hostId {info.get('hostId')} != {expected_host}")
    if expected_device and info.get("deviceId") != expected_device:
        raise RuntimeError(f"host.info deviceId {info.get('deviceId')} != {expected_device}")
    if mode == "hang":
        print("HANG_OK")
        return
    if mode == "token":
        print("TOKEN_OK")
        return
    agents = {a["backend"]: a for a in info.get("agents", [])}
    if agents.get("claude", {}).get("installed"):
        raise RuntimeError(f"claude is there before its install: {agents}")
    fresh = call(conn, 10, "agents.install", {"backend": "claude"})
    if fresh.get("version") != "2.1.325":
        raise RuntimeError(f"fresh agents.install claude version {fresh}")
    info = call(conn, 11, "host.info", {})
    agents = {a["backend"]: a for a in info.get("agents", [])}
    if not agents.get("claude", {}).get("installed"):
        raise RuntimeError(f"claude not detected after its install: {agents}")
    if not agents.get("opencode", {}).get("installed"):
        raise RuntimeError(f"opencode not detected: {agents}")

    call(conn, 2, "credentials.put", {
        "backend": "claude",
        "kind": "oauth-token",
        "value": "sk-ant-container-verify-token",
    })
    info = call(conn, 3, "host.info", {})
    claude = [a for a in info.get("agents", []) if a["backend"] == "claude"][0]
    if claude.get("ok") is not True:
        raise RuntimeError(f"claude login probe not ok after credentials.put: {claude}")

    call(conn, 4, "credentials.put", {
        "backend": "opencode",
        "kind": "auth-export",
        "value": "{\"providers\":{}}",
    })
    status = call(conn, 5, "credentials.status", {"backend": "opencode"})
    if status.get("configured") is not True:
        raise RuntimeError(f"opencode not configured after import: {status}")

    updated = call(conn, 6, "agents.update", {"backend": "opencode"})
    if updated.get("version") != "2.6.4":
        raise RuntimeError(f"agents.update opencode version {updated}")
    installed = call(conn, 7, "agents.install", {"backend": "claude"})
    if installed.get("version") != "2.1.325":
        raise RuntimeError(f"agents.install claude version {installed}")
    print("CONTROL_OK")


main()
PY

mapped=$(docker port "$container" 8443/tcp | head -1)
port="${mapped##*:}"
if ! python3 "$tmp/control.py" "$pin" "$port" pair "$code" "$host_id" > "$tmp/control.out"; then
  fail "the control-channel verification failed"
fi
grep -q '^CONTROL_OK$' "$tmp/control.out" || fail "control verification did not complete"
token=$(sed -n 's/^ISSUED_TOKEN=//p' "$tmp/control.out")
[ -n "$token" ] || fail "pairing issued no device token"
ok "control channel: probes, credentials.put import, credentials.status, agents.update/install"

# 9. Every agent spawn (probes, install/update, auth import) kept the uid split, cleared all
# capability sets, failed setuid(1001), got EACCES on /data/writer and never leaked the Claude token.
probe_log=$(host_exec cat /data/vault/agent-probe.log)
assert_agent_reports "$probe_log"

# 9b. B2: a hanging agent CLI must be killed by the host (the host uid has no CAP_KILL; the
# signal goes from a short-lived helper that took the agent uid). `host.info` returns on its
# probe timeout and the hanging process is gone.
agent_exec sh -c 'rm -f /data/agents/bin/opencode; printf "#!/bin/sh\necho \$\$ > /data/vault/hang.pid\nsleep 120\n" > /data/agents/bin/opencode; chmod 0755 /data/agents/bin/opencode'
if ! python3 "$tmp/control.py" "$pin" "$port" hang "$token" "$host_id" > "$tmp/hang.out"; then
  fail "host.info did not return while an agent CLI hung"
fi
grep -q '^HANG_OK$' "$tmp/hang.out" || fail "host.info hang check did not complete"
hang_pid=$(host_exec cat /data/vault/hang.pid | tr -d '\r\n ')
[ -n "$hang_pid" ] || fail "the hanging fake CLI did not record its pid"
tries=0
until host_exec sh -c "[ ! -d /proc/$hang_pid ]"; do
  tries=$((tries + 1))
  if [ "$tries" -ge 20 ]; then fail "the hanging agent CLI (pid $hang_pid) survived the probe timeout"; fi
  sleep 0.5
done
ok "a hanging agent CLI is killed through the agent-uid helper and host.info returns"

# 9c. A start over a used /data/agents (`docker restart` keeps it, the recreate below does not): the
# entrypoint sets the owners and modes in it again and the launcher is as it was, and a folder the
# agent put in the place of its own `writer` link is replaced.
agent_exec sh -c 'rm -f /data/agents/bin/writer && mkdir -p /data/agents/bin/writer/writer'
docker restart "$container" >/dev/null
wait_healthy
assert_launcher
agent_exec /data/agents/bin/writer --version >/dev/null || fail "the agent's own writer link was not restored"
ok "a restart keeps the launcher and restores the agent's own link over a folder"

# 10. Identity is stable across a container recreate with the same volumes and hostname.
device_id=$(host_exec cat /data/writer/device-id | first_line)
[ -n "$device_id" ] || fail "the host wrote no device-id"
is_uuid "$device_id" || fail "the device-id first line is not a uuid: '$device_id'"
if [ -n "$(host_exec sh -c 'find /home -mindepth 1 | head -1')" ]; then
  fail "the host wrote under /home"
fi
docker rm -f "$container" >/dev/null
start_container two
wait_healthy
device_id2=$(host_exec cat /data/writer/device-id | first_line)
[ "$device_id2" = "$device_id" ] ||
  fail "device-id changed across recreate: '$device_id' -> '$device_id2'"
mapped=$(docker port "$container" 8443/tcp | head -1)
port="${mapped##*:}"
if ! python3 "$tmp/control.py" "$pin" "$port" token "$token" "$host_id" "$device_id" > "$tmp/recreate.out"; then
  fail "the control channel failed on the recreated container"
fi
grep -q '^TOKEN_OK$' "$tmp/recreate.out" || fail "recreated container did not keep identity/auth"
ok "identity and pairing stable across a container recreate"

# 11. The vault group-write contract on a fresh container from the same image.
sh "$script_dir/verify-vault-group-write.sh" "$image"

echo "OK: container privilege and vault verification passed"
