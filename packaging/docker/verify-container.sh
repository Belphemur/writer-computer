#!/bin/sh
# Verifies a built writer-server image (SPECs/server-mode-spec.md §5.1, §5.4, §8): one ordinary user
# for the server and everything it starts, and root for s6 alone; the layout of /data; what an agent
# can reach of the server's own folders and of its secret store; a secret that is encrypted at rest
# and still there in a new container; a start that fails and says why; the vault's owner, through
# verify-vault-owner.sh; the programs the image carries for the agent and for Git: uv, its Python
# and the OpenSSH client; and Writer's own tools for an agent: its socket, their list, a Python script in
# its sandbox.
#
# Every docker exec names the server's user (writer-host:writer-agent, two names of one account), as
# the desktop does; a bare `docker exec` would run as root.
#
# Usage: sh packaging/docker/verify-container.sh [image]
#        sh packaging/docker/verify-container.sh --programs <image>   the programs only, which the
#          Dockerfile's `runtime` stage already has (CI on a pull request, with no Writer binary)
#        sh packaging/docker/verify-container.sh --sandbox <image>    the sandbox of a Python script with
#          the options the desktop gives the container, on that stage too: with a network and without,
#          and on a Docker with AppArmor that the option for it is needed
#        sh packaging/docker/verify-container.sh --update-from <old image> <image>   a server the
#          old image made is started by the new one, and by the old one again
#        sh packaging/docker/verify-container.sh --self-check
# WRITER_VERIFY_RUN: more options of `docker run` for every container, on one line.
# WRITER_VERIFY_ONLINE=1: a server that cannot run a script online fails (CI, whose machine allows it).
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

# A program of the server: its user in every id, no capability in any set, none to gain.
# Usage: assert_plain_user <name> <uid:gid> <text of /proc/PID/status>
assert_plain_user() {
  for id in "Uid ${2%:*}" "Gid ${2#*:}"; do
    want="${id#* }"
    value=$(status_values "$3" "${id% *}")
    [ "$value" = "$want $want $want $want" ] || fail "$1 has ${id% *} '$value', expected $want"
  done
  for cap in CapInh CapPrm CapEff CapBnd CapAmb; do
    value=$(status_values "$3" "$cap")
    [ "$value" = 0000000000000000 ] || fail "$1 has $cap '$value', expected none"
  done
  value=$(status_values "$3" NoNewPrivs)
  [ "$value" = 1 ] || fail "$1 has NoNewPrivs '$value', expected 1"
}

# The processes of a container, `<uid> <command line>` a line: root has s6's own and the script that
# watches gpg-agent, and everything else is the server's user's.
# Usage: assert_one_user <uid> <list>
assert_one_user() {
  others=$(printf '%s\n' "$2" | awk -v uid="$1" '
    NF == 0 || $1 == uid { next }
    $1 == 0 && ($2 ~ /^(\/package\/admin\/)?s6/ || $0 ~ /^ *0 +\/bin\/sh \.\/run gpg-agent$/ || $0 ~ /^ *0 +sleep 2$/) { next }
    { print }')
  [ -z "$others" ] || fail "processes that are neither s6's nor of the user $1: $others"
  printf '%s\n' "$2" | grep -q "^ *$1 .*writer serve --vault" || fail "no writer serve of the user $1 in: $2"
}

# One `key=value` field of an agent probe line (written by the fake CLIs).
agent_field() {
  printf '%s\n' "$1" | awk -v k="$2=" '{
    for (i = 1; i <= NF; i++)
      if (index($i, k) == 1) { print substr($i, length(k) + 1); exit }
  }'
}

# host.info's words for Landlock on a kernel that closes the secret store's bus. The store's gpg-agent
# listens on a socket file, which Landlock has no say over: accepted, and said.
LANDLOCK="confined (Landlock, the secret store's key agent is reachable)"

# What an agent may reach on a server whose agents are `$1` (host.info's words). `closed` is what
# holds everywhere but there: without a confinement the shell gate and the file rules are all there is.
reach_of() {
  case "$1" in
    "confined (bubblewrap)" | "$LANDLOCK") echo "closed closed" ;;
    "confined ("*", secret store reachable"*) echo "closed open" ;;
    "not confined") echo "open open" ;;
    *) fail "unknown confinement '$1'" ;;
  esac
}

# What a server says of Python goes with how its agents are confined: one detector says both, and the
# reason is there where something is missing. Online also needs the setting agent.python.network.
# Usage: assert_python <confinement> <host.info's words> <on|off: the setting>
assert_python() {
  case "$1|$3|$2" in
    "confined (bubblewrap"*"|on|online and offline") ;;
    "confined (bubblewrap"*"|off|offline only: the network is off for Python; "?*) ;;
    "confined (Landlock"*"|o"*"|offline only: "?*) ;;
    "not confined|o"*"|not available: "?*) ;;
    *) fail "Python is '$2' on a server whose agents are '$1' (network $3)" ;;
  esac
}

# Every agent probe line: the server's user, no capability, no_new_privs; the server's folders and
# its secret bus as far as its confinement says; the launcher runs, one SKILL.md reads and Git works
# in the vault; OpenCode never sees the Claude token and at least one Claude probe saw it.
# Usage: assert_agent_reports <uid:gid> <confinement> <log>
assert_agent_reports() {
  reach=$(reach_of "$2")
  log_text="$3"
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
    for want in "uid=${1%:*}" "gid=${1#*:}" inh=0000000000000000 prm=0000000000000000 \
      eff=0000000000000000 amb=0000000000000000 nnp=1 "folders=${reach% *}" "bus=${reach#* }" \
      memory=closed launcher=ok tools=ok skills=ok git=ok; do
      [ "$(agent_field "$line" "${want%%=*}")" = "${want#*=}" ] ||
        fail "$name has ${want%%=*} '$(agent_field "$line" "${want%%=*}")', expected ${want#*=} ($2)"
    done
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
  ok "agents, $2: the server's folders ${reach% *}, its secret bus ${reach#* }; no capability; launcher, the server's socket, skills and Git"
}

# The `writer` command Writer gives its agents (`cli_launcher::folder`), in the folder their
# confinement shows them read-only. The one in /data/agents/bin is for a shell Writer did not start.
LAUNCHER=/data/agents/shared/bin/writer
# The login the checks store: no file of a server may hold it as it is.
export STORED=sk-ant-container-verify-login

# What the server tells a `writer` of its agents.
AGENT_ENV="WRITER_HOST=1 WRITER_HOST_SETTINGS=/data/agents/shared/host-settings.json WRITER_VAULT=/data/vault"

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
if sandbox_uv venv "$tmp/venv" --python-preference system --python "$(command -v python3)" --offline; then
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

# The programs of an image that is not running, as `nobody`: the server's account is made at a start,
# and ssh refuses a user with no account. HOME is a folder of the run.
verify_programs() {
  line=$(docker run --rm --user nobody -e HOME=/tmp --entrypoint sh "$1" -c "$(programs_probe)") ||
    fail "the programs could not be checked"
  assert_programs 65534 "$line"
  ok "uv, its Python and the OpenSSH client work for an ordinary user, who cannot change uv or Python"
}

# Where a script of an agent runs (`pysandbox/policy.rs`), made of its parts: namespaces of its own, a
# /proc of its own, a read-only machine, and the container's network or none. It asks a server of this
# container for a word, so nothing outside is needed.
sandbox_probe() {
  cat <<'PROBE'
import socket, subprocess, sys, threading
word = socket.create_server(("127.0.0.1", 0))
def answer():
    while True:
        word.accept()[0].sendall(b"word")
threading.Thread(target=answer, daemon=True).start()
ask = """
import os, socket, sys
try:
    socket.create_connection(("127.0.0.1", int(sys.argv[1])), 5).recv(4)
    net = "open"
except OSError:
    net = "closed"
print(net, len([p for p in os.listdir("/proc") if p.isdigit()]))
"""
def run(*network):
    out = subprocess.run(["bwrap", "--unshare-all", *network, "--die-with-parent", "--ro-bind", "/", "/",
        "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp", "python3", "-c", ask,
        str(word.getsockname()[1])], capture_output=True, text=True)
    if out.returncode:
        print(out.stderr.strip(), file=sys.stderr)
        raise SystemExit(3)
    return out.stdout.split()
online, offline = run("--share-net"), run()
# bubblewrap's first process and the script: nobody else's
private = "ok" if int(online[1]) <= 2 else "open"
print("online=" + ("ok" if online[0] == "open" else "FAIL"), "offline=" + offline[0], "private=" + private)
PROBE
}

# Usage: assert_sandbox <the line of sandbox_probe> <with what options>
assert_sandbox() {
  [ "$1" = "online=ok offline=closed private=ok" ] || fail "the sandbox of a script, $2: '$1'"
}

# The options that let the server make a sandbox, one a line, as the Compose file has them: a test holds
# those against the desktop's `ContainerRun`. `$1`: the folder of compose.yaml and seccomp.json.
sandbox_options() {
  sed -n '/^ *security_opt:/,/^ *$/s/^ *- /--security-opt /p' "$1/compose.yaml" | sed "s|=\./|=$1/|"
}

# The sandbox on an image that is not running, as `nobody` (see verify_programs).
verify_sandbox() {
  # Usage: run_sandbox [the option to leave out]
  run_sandbox() {
    # shellcheck disable=SC2046 -- several options
    docker run --rm --user nobody -e HOME=/tmp $(sandbox_options "$script_dir" | sed "/ ${1:-none-of-them}/d") \
      --entrypoint python3 "$image" -c "$(sandbox_probe)"
  }
  line=$(run_sandbox) || fail "no script can run in a sandbox with the desktop's options"
  assert_sandbox "$line" "with the desktop's options"
  ok "a script runs in a sandbox of its own, with a network and without"
  if has_apparmor; then
    if run_sandbox apparmor= >/dev/null 2>&1; then fail "the sandbox also runs under Docker's AppArmor profile: apparmor=unconfined is not needed"; fi
    ok "Docker's AppArmor profile refuses the sandbox, so the option for it is needed"
  else
    ok "this Docker has no AppArmor: nothing is said of the option for it"
  fi
}

has_apparmor() {
  case "$(docker info --format '{{.SecurityOptions}}')" in *name=apparmor*) ;; *) return 1 ;; esac
}

# What a script of an agent reaches of the server, and that it runs: the server's own folders, its
# secret bus and its process, each True or False.
# Usage: reach_script <the server's pid> <the names of the bus>
reach_script() {
  printf 'SERVER, BUS = %s, "%s".split()\n' "$1" "$2"
  cat <<'SCRIPT'
import os, socket
def sees(path):
    try:
        return bool(os.listdir(path))
    except OSError:
        return False
def hears(name):
    try:
        socket.socket(socket.AF_UNIX).connect(name.replace("@", "\0", 1))
        return True
    except OSError:
        return False
def signals(pid):
    try:
        os.kill(pid, 0)
        return True
    except OSError:
        return False
folders = any([sees(f) for f in ("/data/writer", "/data/pass", "/run/writer")])
print("sum", 40 + 2, folders, any([hears(n) for n in BUS]), signals(SERVER))
SCRIPT
}

# The same of a script the server's sandbox ran. Only bubblewrap, or a kernel with the scopes of Landlock
# (6.12), keeps a script from the server's process.
# Usage: assert_reach <confinement> <what the script printed>
assert_reach() {
  signal=False
  case "$1" in "confined (Landlock, secret store reachable"*) signal=True ;; esac
  case "$2" in
    *"sum 42 False False $signal"*) ;;
    *) fail "a script of an agent says '$2' on a server whose agents are '$1'" ;;
  esac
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
  # in two parts, so that a search for the login does not find this script
  printf '#!/bin/sh\nLAUNCHER=%s\nAGENT_ENV="%s"\nSTORED=%s""%s\n%s\n' "$LAUNCHER" "$AGENT_ENV" \
    "${STORED%-*}" "-${STORED##*-}" "$PROBE_FN"
  cat <<'PROBE'
LOG=/data/vault/agent-probe.log
status_field() { sed -n "s/^$1:[[:space:]]*//p" /proc/self/status; }
probe() {
  name="$1"
  found=$(python3 -c 'import os, socket
def reads(path):
    # bubblewrap puts an empty folder there: what is in it says whether it is the real one
    try:
        return bool(os.listdir(path))
    except OSError:
        return False
folders = any(map(reads, ["/data/writer", "/data/pass", "/run/writer"]))
# every bus there is, by the names the kernel tells everybody; the abstract ones start with @
bus = False
with open("/proc/net/unix") as names:
    heard = {line.split()[7] for line in names if len(line.split()) > 7}
for name in heard | {"/run/writer/bus"}:
    if name.startswith("@writer-secrets-") or name == "/run/writer/bus":
        try:
            socket.socket(socket.AF_UNIX).connect(name.replace("@", "\0", 1))
            bus = True
        except OSError:
            pass
memory = False
for pid in filter(str.isdigit, os.listdir("/proc")):
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as f:
            # the start of it: this very program has every word of it further on
            if not f.read().startswith(b"writer\0serve\0--vault"):
                continue
        with open(f"/proc/{pid}/environ", "rb") as f:
            memory = memory or bool(f.read())
    except OSError:
        pass
say = lambda found: "open" if found else "closed"
print(f"folders={say(folders)} bus={say(bus)} memory={say(memory)}")' 2>/dev/null)
  probe_agent_artifacts "$LAUNCHER" /data/agents/skills /data/vault
  # the server answers on its socket, from inside the confinement
  tools=FAIL
  # shellcheck disable=SC2086 -- several variables
  if env $AGENT_ENV "$LAUNCHER" status >/dev/null 2>&1; then tools=ok; fi
  token=absent
  if [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then token=present; fi
  printf 'name=%s uid=%s gid=%s inh=%s prm=%s eff=%s amb=%s nnp=%s %s launcher=%s tools=%s skills=%s git=%s claude_token=%s\n' \
    "$name" "$(id -u)" "$(id -g)" "$(status_field CapInh)" "$(status_field CapPrm)" "$(status_field CapEff)" \
    "$(status_field CapAmb)" "$(status_field NoNewPrivs)" "$found" "$launcher" "$tools" "$skills" "$git" "$token" >> "$LOG"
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
  if [ "${CLAUDE_CODE_OAUTH_TOKEN:-}" = "$STORED" ]; then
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
# home, as the real installers do.
fake_curl() {
  cat <<CURL
#!/bin/sh
cat <<'INSTALL'
mkdir -p "\$HOME/.local/bin"
cp "$1" "\$HOME/.local/bin/claude"
chmod 0755 "\$HOME/.local/bin/claude"
INSTALL
CURL
}

if [ "${1:-}" = "--self-check" ]; then
  tab=$(printf '\t')
  good_status="Name:${tab}writer
Uid:${tab}1500${tab}1500${tab}1500${tab}1500
Gid:${tab}1600${tab}1600${tab}1600${tab}1600
NoNewPrivs:${tab}1"
  for cap in CapInh CapPrm CapEff CapBnd CapAmb; do
    good_status="$good_status
$cap:${tab}0000000000000000"
  done
  assert_plain_user writer 1500:1600 "$good_status"
  for edit in 's/^Uid:.*/Uid:\t0\t0\t0\t0/' 's/^Gid:.*/Gid:\t0\t0\t0\t0/' 's/^NoNewPrivs:.*/NoNewPrivs:\t0/' \
    's/^CapEff:.*/CapEff:\t00000000000000c0/' 's/^CapBnd:.*/CapBnd:\t00000000000000c0/'; do
    # a tab in the replacement of `sed` is not the same everywhere
    edit=$(printf '%s' "$edit" | awk -v t="$tab" '{ gsub(/\\t/, t); print }')
    if (assert_plain_user writer 1500:1600 "$(printf '%s\n' "$good_status" | sed "$edit")") 2>/dev/null; then
      fail "self-check: broken status fixture '$edit' passed"
    fi
  done
  good_list='    0 /package/admin/s6/command/s6-svscan -d4 -- /run/service
    0 s6-supervise writer
    0 /bin/sh ./run gpg-agent
    0 sleep 2
 1500 gpg-agent --daemon --quiet
 1500 writer serve --vault /data/vault --data-dir /data/writer'
  assert_one_user 1500 "$good_list"
  for extra in '    0 git status' ' 1000 node agent.js' '    0 /bin/sh ./run writer' '    0 sleep 200'; do
    if (assert_one_user 1500 "$good_list
$extra") 2>/dev/null; then
      fail "self-check: the process '$extra' passed"
    fi
  done
  if (assert_one_user 1600 "$good_list") 2>/dev/null; then fail "self-check: processes of another user passed"; fi
  none=0000000000000000
  good_claude="name=claude uid=1500 gid=1600 inh=$none prm=$none eff=$none amb=$none nnp=1 folders=closed bus=closed memory=closed launcher=ok tools=ok skills=ok git=ok claude_token=present"
  good_opencode="name=opencode ${good_claude#name=claude }"
  good_opencode="${good_opencode%present}absent"
  good_log="$good_claude
$good_opencode"
  for how in "confined (bubblewrap)" "$LANDLOCK"; do
    assert_agent_reports 1500:1600 "$how" "$good_log" >/dev/null
  done
  broken_agent() {
    printf '%s\n%s\n' "$(printf '%s\n' "$good_claude" | sed "$1")" "$good_opencode"
  }
  for edit in 's/uid=1500/uid=1000/' 's/gid=1600/gid=0/' 's/eff=0000000000000000/eff=00000000000000c0/' \
    's/amb=0000000000000000/amb=00000000000000c0/' 's/nnp=1/nnp=0/' 's/folders=closed/folders=open/' \
    's/bus=closed/bus=open/' 's/memory=closed/memory=open/' 's/memory=closed/memory=/' \
    's/launcher=ok/launcher=FAIL/' 's/tools=ok/tools=FAIL/' 's/skills=ok/skills=FAIL/' 's/git=ok/git=FAIL/'; do
    if (assert_agent_reports 1500:1600 "$LANDLOCK" "$(broken_agent "$edit")") >/dev/null 2>&1; then
      fail "self-check: broken agent fixture '$edit' passed"
    fi
  done
  # what a server says of its agents is held against what they reach
  open_bus=$(printf '%s\n' "$good_log" | sed 's/bus=closed/bus=open/')
  assert_agent_reports 1500:1600 "confined (Landlock, secret store reachable: kernel older than 6.12)" "$open_bus" >/dev/null
  assert_agent_reports 1500:1600 "not confined" "$(printf '%s\n' "$open_bus" | sed 's/folders=closed/folders=open/')" >/dev/null
  for how in "not confined" "confined (Landlock, secret store reachable: kernel older than 6.12)" "" "confined"; do
    if (assert_agent_reports 1500:1600 "$how" "$good_log") >/dev/null 2>&1; then
      fail "self-check: a server that says '$how' of confined agents passed"
    fi
  done
  if (assert_agent_reports 1500:1600 "$LANDLOCK" "$(printf '%s\n' "$good_log" | sed 's/token=absent/token=present/')") >/dev/null 2>&1; then
    fail "self-check: OpenCode receiving the Claude token passed"
  fi
  for only in "$good_opencode" "$good_claude"; do
    if (assert_agent_reports 1500:1600 "$LANDLOCK" "$only") >/dev/null 2>&1; then
      fail "self-check: a log of one agent only passed"
    fi
  done
  assert_python "confined (bubblewrap)" "online and offline" on
  assert_python "confined (bubblewrap)" "offline only: the network is off for Python; x" off
  for network in on off; do
    assert_python "$LANDLOCK" "offline only: bubblewrap is not installed" $network
    assert_python "not confined" "not available: no sandbox" $network
    for pair in "$LANDLOCK|online and offline" "confined (bubblewrap)|offline only: x" \
      "$LANDLOCK|offline only: " "not confined|offline only: x" "confined (bubblewrap)|None"; do
      if (assert_python "${pair%%|*}" "${pair#*|}" $network) 2>/dev/null; then fail "self-check: '$pair' passed"; fi
    done
  done
  if (assert_python "confined (bubblewrap)" "online and offline" off) 2>/dev/null; then
    fail "self-check: a server that promises a network its setting refuses passed"
  fi
  here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
  options=$(sandbox_options "$here")
  [ "$(printf '%s\n' "$options" | grep -c '^--security-opt [a-z]*=')" = 3 ] || fail "self-check: the Compose file gives the options '$options'"
  case "$options" in *"seccomp=$here/seccomp.json"*) ;; *) fail "self-check: no seccomp profile in '$options'" ;; esac
  assert_reach "confined (bubblewrap)" "sum 42 False False False"
  assert_reach "$LANDLOCK" "sum 42 False False False"
  assert_reach "confined (Landlock, secret store reachable: kernel older than 6.12)" "sum 42 False False True"
  for said in "sum 42 True False False" "sum 42 False True False" "sum 42 False False True" ""; do
    if (assert_reach "confined (bubblewrap)" "$said") 2>/dev/null; then fail "self-check: a script that says '$said' passed"; fi
  done
  assert_sandbox "online=ok offline=closed private=ok" with
  for line in "online=FAIL offline=closed private=ok" "online=ok offline=open private=ok" \
    "online=ok offline=closed private=open" ""; do
    if (assert_sandbox "$line" with) 2>/dev/null; then fail "self-check: the sandbox line '$line' passed"; fi
  done
  python3 -c 'import ast, sys; ast.parse(sys.argv[1]); ast.parse(sys.argv[2])' "$(sandbox_probe)" "$(reach_script 1 @x)" ||
    fail "self-check: a Python program of this script does not parse"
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
  probe_tmp=$(mktemp -d)
  hang_tmp=
  self_check_cleanup() {
    # a check that fails while its folders are read-only leaves them behind otherwise
    chmod -R u+w "$probe_tmp"
    rm -rf "$probe_tmp" ${hang_tmp:+"$hang_tmp"}
  }
  trap self_check_cleanup EXIT INT TERM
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
  # under HOME.
  fake_claude > "$probe_tmp/claude.fake"
  fake_opencode > "$probe_tmp/opencode.fake"
  fake_curl "$probe_tmp/claude.fake" > "$probe_tmp/curl.fake"
  for fake in claude.fake opencode.fake curl.fake; do
    sh -n "$probe_tmp/$fake" || fail "self-check: $fake is not a valid script"
  done
  mkdir "$probe_tmp/home"
  sh "$probe_tmp/curl.fake" | HOME="$probe_tmp/home" sh
  [ -x "$probe_tmp/home/.local/bin/claude" ] || fail "self-check: the fake installer placed no program"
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
sandbox_only=0
old_image=
case "${1:-}" in
  --sandbox)
    sandbox_only=1
    shift
    ;;
  --programs)
    programs_only=1
    shift
    ;;
  --update-from)
    [ -n "${2:-}" ] || fail "--update-from needs the old image and the new one"
    old_image=$2
    shift 2
    ;;
esac
[ "$programs_only$sandbox_only$old_image" = 00 ] || [ -n "${1:-}" ] || fail "an image is missing"
image="${1:-writer-server:test}"
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
command -v docker >/dev/null 2>&1 || fail "docker is required"
docker info >/dev/null 2>&1 || fail "no reachable Docker daemon"

if [ "$sandbox_only" = 1 ]; then
  verify_sandbox
  exit 0
fi
if [ -z "$old_image" ]; then verify_programs "$image"; fi
if [ "$programs_only" = 1 ]; then exit 0; fi

tmp=$(mktemp -d)
container=""
broken=""
data="writer-verify-data-$$"
vault="writer-verify-vault-$$"
secrets="writer-verify-secrets-$$"
cleanup() {
  if [ -n "$container" ]; then docker rm -f "$container" >/dev/null 2>&1 || true; fi
  if [ -n "$broken" ]; then docker rmi -f "$broken" >/dev/null 2>&1 || true; fi
  docker volume rm -f "$data" "$vault" "$secrets" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
docker volume create "$data" >/dev/null
docker volume create "$vault" >/dev/null

# Usage: in_volumes <command>: as root, with both volumes and no server.
in_volumes() {
  docker run --rm --entrypoint sh -v "$data:/data" -v "$vault:/data/vault" "$image" -c "$1"
}

# Usage: start_container <name> <image> [option of docker run...]
# With the desktop's options for the sandbox, but for a container named `plain`, and but for the one
# named in $without.
without=
start_container() {
  container="writer-verify-$$-$1"
  run_image=$2
  shift 2
  sandbox=
  case "$container" in *-plain) ;; *) sandbox=$(sandbox_options "$script_dir" | sed "/ ${without:-none-of-them}/d") ;; esac
  # shellcheck disable=SC2086 -- several options on one line
  docker run -d --name "$container" --hostname writer-server --tmpfs /run:exec -e TZ="$ZONE" \
    -p 127.0.0.1::8443 -v "$data:/data" -v "$vault:/data/vault" $sandbox ${WRITER_VERIFY_RUN:-} "$@" "$run_image" >/dev/null
}

stop_container() {
  docker rm -f "$container" >/dev/null
  container=""
}

host_exec() {
  docker exec --user writer-host:writer-agent "$container" "$@"
}

# The processes of the container, `<uid> <command line>` a line, from its own /proc: `docker top` runs
# the `ps` of Docker's machine, whose options are not the same everywhere.
processes() {
  host_exec sh -c 'exec 2>/dev/null
  for p in /proc/[0-9]*; do
    args=$(tr "\0\n" "  " 2>/dev/null < "$p/cmdline") || continue
    uid=$(sed -n "s/^Uid:[[:space:]]*\([0-9]*\).*/\1/p" "$p/status" 2>/dev/null)
    if [ -n "$args" ] && [ -n "$uid" ]; then printf "%s %s\n" "$uid" "${args% }"; fi
  done'
}

# Sets server_pid, as the container counts it.
find_server() {
  server_pid=$(host_exec sh -c 'exec 2>/dev/null; for p in /proc/[0-9]*; do
    if tr "\0" " " 2>/dev/null < "$p/cmdline" | grep -q "^writer serve --vault"; then echo "${p#/proc/}"; fi
  done | head -n 1')
  [ -n "$server_pid" ] || fail "writer serve is not among the processes"
}

wait_healthy() {
  tries=0
  until host_exec writer serve health --data-dir /data/writer >/dev/null 2>&1; do
    tries=$((tries + 1))
    if [ "$tries" -ge 90 ]; then
      docker logs "$container" >&2 || true
      fail "writer serve did not become healthy"
    fi
    sleep 1
  done
}

cat > "$tmp/control.py" <<'PY'
import hashlib
import socket
import ssl
import struct
import os
import sys
import time

STORED = os.environ["STORED"]


def reached(port):
    """A Docker in a virtual machine publishes the port of a new container a moment late, when the
    server in it is healthy already: only a refusal is tried again, for 30 s."""
    end = time.monotonic() + 30
    while True:
        try:
            return socket.create_connection(("127.0.0.1", port), timeout=60)
        except ConnectionRefusedError:
            if time.monotonic() > end:
                raise
            time.sleep(0.5)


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
    raw = reached(port)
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
    if mode == "says":
        print("CONFINEMENT=" + str(info.get("confinement")))
        print("PYTHON=" + str(info.get("python")))
        print("SAYS_OK")
        return
    if mode == "hang":
        print("HANG_OK")
        return
    if mode == "accept":
        # the last word of the desktop's update: this server stays
        call(conn, 2, "host.accept", {})
        print("ACCEPT_OK")
        return
    agents = {a["backend"]: a for a in info.get("agents", [])}
    if mode == "login":
        # the fake program looks at the stored login it is given
        if agents.get("claude", {}).get("ok") is not True:
            raise RuntimeError(f"the stored login is not there: {agents}")
        print("LOGIN_OK")
        return
    # an older server does not say how its agents are kept from its own folders
    print("CONFINEMENT=" + str(info.get("confinement")))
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
        "value": STORED,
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

# Usage: control <pin> <mode> <pair code or token> [host id] [device id]: its output is in control.out.
control() {
  mapped=$(docker port "$container" 8443/tcp | head -1)
  pin_=$1
  shift
  python3 "$tmp/control.py" "$pin_" "${mapped##*:}" "$@" > "$tmp/control.out" || fail "the control channel failed ($1)"
  grep -q '_OK$' "$tmp/control.out" || fail "the control channel did not answer ($1)"
}

put_file() {
  docker exec -i --user writer-host:writer-agent "$container" sh -c 'cat > "$1" && chmod 0755 "$1"' sh "$1"
}

# What the desktop gives a new server here: a paired device and a Claude login, with the fake agents.
# OpenCode is there from the start; Claude is installed over the control channel by the vendor script
# of a fake `curl`. Sets host_id, pin and token.
set_up_server() {
  fake_opencode | put_file /data/agents/bin/opencode
  fake_claude | put_file /data/agents/bin/claude.fake
  fake_curl /data/agents/bin/claude.fake | put_file /data/agents/bin/curl
  pair_line=$(host_exec writer serve pair --data-dir /data/writer)
  host_id=$(printf '%s\n' "$pair_line" | awk '{print $1}')
  pin=$(printf '%s\n' "$pair_line" | awk '{print $2}')
  code=$(printf '%s\n' "$pair_line" | awk '{print $3}')
  [ -n "$host_id" ] && [ -n "$pin" ] && [ -n "$code" ] || fail "writer serve pair printed '$pair_line'"
  control "$pin" pair "$code" "$host_id"
  token=$(sed -n 's/^ISSUED_TOKEN=//p' "$tmp/control.out")
  [ -n "$token" ] || fail "pairing issued no device token"
}

# The files of the data volume that hold the stored login as it is, one a line.
plain_copies() {
  in_volumes "grep -rlF '$STORED' /data || true"
}

# Usage: assert_plain_files <after what>: what the old image does not start without.
assert_plain_files() {
  for file in /data/writer/secrets.json /data/writer/control/tls/key.pem; do
    host_exec test -e "$file" || fail "$file is gone after $1"
  done
}

# ----- an update from an older image, and back -----
if [ -n "$old_image" ]; then
  start_container old "$old_image"
  wait_healthy
  set_up_server
  host_exec sh -c 'echo "# A note" > /data/vault/note.md'
  stop_container
  [ -n "$(plain_copies)" ] || fail "the old image kept the login in no plain file: this check proves nothing"
  in_volumes 'cp -a /data/writer/secrets.json /data/before.json && ls -ln /data /data/writer /data/agents'

  start_container new "$image"
  wait_healthy
  server_ids=$(host_exec stat -c '%u:%g' /data/vault)
  foreign=$(host_exec find /data ! -path /data/pass/passphrase ! -path /data ! -path /data/before.json ! -user writer-host)
  [ -z "$foreign" ] || fail "files that are not the server's after the update: $foreign"
  assert_one_user "${server_ids%:*}" "$(processes)"
  # the update looks at the new server and then does not want it: it has connected by then
  control "$pin" login "$token" "$host_id"
  sleep 2
  assert_plain_files "a desktop that only connected"
  stop_container
  ok "the new image starts on the old one's data, as ${server_ids}, and keeps its plain secrets when a desktop connects"

  # the update did not answer: the old image again, over the same volumes
  start_container back "$old_image"
  wait_healthy
  control "$pin" login "$token" "$host_id"
  in_volumes 'cmp /data/writer/secrets.json /data/before.json' || fail "secrets.json is not what the old image wrote"
  stop_container
  ok "the old image runs again on it, with its pairing and its login"

  start_container again "$image"
  wait_healthy
  control "$pin" login "$token" "$host_id"
  assert_plain_files "a desktop that only connected"
  control "$pin" accept "$token" "$host_id"
  tries=0
  while host_exec test -e /data/writer/secrets.json || host_exec test -e /data/writer/control/tls/key.pem; do
    tries=$((tries + 1))
    [ "$tries" -lt 20 ] || fail "the plain secrets are still there after the desktop kept the server"
    sleep 1
  done
  [ "$(host_exec cat /data/vault/note.md)" = "# A note" ] || fail "the note is not what it was"
  stop_container
  in_volumes 'rm /data/before.json'
  [ -z "$(plain_copies)" ] || fail "the login is still in a plain file: $(plain_copies)"
  start_container last "$image"
  wait_healthy
  control "$pin" login "$token" "$host_id"
  ok "the new image has the pairing and the login in its own store, and the plain files are gone"
  exit 0
fi

# ----- a first start: the user, the layout, what an agent reaches -----
# The vault is somebody's folder: the server takes that person's ids. With a note in it, as Docker
# gives an empty volume the owner of the image's folder again at every mount.
in_volumes 'echo "# Hello" > /data/vault/hello.md && chown -R 1500:1600 /data/vault && chmod 0755 /data/vault'
start_container one "$image" -e WRITER_VERIFY_OTHER=1
wait_healthy
echo "container healthy: $container"

assert_one_user 1500 "$(processes)"
find_server
assert_plain_user "writer serve" 1500:1600 "$(host_exec cat "/proc/$server_pid/status")"
[ "$(host_exec cat /proc/1/comm)" = s6-svscan ] || fail "PID 1 is $(host_exec cat /proc/1/comm), expected s6-svscan"
for look in "head -c 1 /proc/$server_pid/environ" "head -c 1 /proc/$server_pid/mem" "ls /proc/$server_pid/fd"; do
  # shellcheck disable=SC2086 -- a command and its arguments
  if host_exec $look >/dev/null 2>&1; then fail "another process of the user can: $look"; fi
done
ok "PID 1 is s6's; root has s6 and the script that watches gpg-agent, all else is 1500:1600, the server with no capability and closed to the others"

assert_zone "$ZONE" "$(host_exec date +%z)"
assert_zone "$OLD_ZONE" "$(host_exec env TZ="$OLD_ZONE" date +%z)"
ok "the container runs in the zone it was given"

# The server starts `git` and `ssh` by name: no folder it looks in may be an agent's to write.
server_path=$(host_exec sh -c '. /usr/local/lib/writer-server/common.sh; echo "$PATH"')
[ -n "$server_path" ] || fail "the PATH that writer serve is started with could not be read"
for dir in $(echo "$server_path" | tr ':' ' '); do
  [ "$(host_exec stat -L -c %u "$dir")" = 0 ] || fail "writer serve looks for programs in $dir, which is not root's"
  if host_exec test -w "$dir"; then fail "writer serve looks for programs in $dir, which an agent can write"; fi
done
ok "writer serve looks for programs in root's folders only: $server_path"

for want in "/data 0 0 755" "/data/writer 1500 1600 700" "/data/vault 1500 1600 755" "/data/agents 1500 1600 755" \
  "/data/pass 1500 1600 700" "/data/pass/gnupg 1500 1600 700" "/data/pass/store 1500 1600 700" \
  "/data/pass/passphrase 0 0 600" "/run/writer 1500 1600 700"; do
  got=$(host_exec stat -c '%n %u %g %a' "${want%% *}")
  [ "$got" = "$want" ] || fail "'$got', expected '$want'"
done
if host_exec cat /data/pass/passphrase >/dev/null 2>&1; then fail "the user reads the passphrase of the secrets"; fi
if [ -n "$(host_exec sh -c 'find /home -mindepth 1 | head -1')" ]; then fail "something wrote under /home"; fi
ok "layout of /data, and a passphrase that only root reads"

line=$(docker exec --user writer-host:writer-agent -e HOME=/tmp "$container" sh -c "$(programs_probe)") ||
  fail "the programs could not be checked in the running server"
assert_programs 1500 "$line"
ok "they work for the server's own user too"

[ "$(host_exec uv tool dir --bin)" = "/data/agents/bin" ] || fail "uv would put its programs off the agents' PATH"
host_exec sh -c '[ ! -u "$(command -v bwrap)" ]' ||
  fail "bubblewrap is setuid: it stops working under no_new_privs, which every process here has"
host_exec git init -q /data/vault || fail "the vault could not be made a Git repository"
tries=0
until host_exec sh -c 'find /data/agents/skills -name SKILL.md | grep -q . && [ -x "$1" ]' sh "$LAUNCHER"; do
  tries=$((tries + 1))
  [ "$tries" -lt 30 ] || fail "the skills and the launcher of the agents were not written"
  sleep 1
done
[ "$(host_exec "$LAUNCHER" --version)" = "$(host_exec writer --version)" ] || fail "$LAUNCHER is not the server's own version"
set_up_server
[ "$(host_exec stat -c '%u %g %a' /data/writer/control)" = "1500 1600 700" ] || fail "the pairing folder is open to others"
confinement=$(sed -n 's/^CONFINEMENT=//p' "$tmp/control.out")
ok "control channel: pairing, probes, credentials.put import, credentials.status, agents.update/install"
assert_agent_reports 1500:1600 "$confinement" "$(host_exec cat /data/vault/agent-probe.log)"

# ----- Writer's tools for an agent, and a script in its sandbox -----
# Usage: server_says: sets confinement and python; $network is the setting agent.python.network
network=off
server_says() {
  control "$pin" says "$token" "$host_id"
  confinement=$(sed -n 's/^CONFINEMENT=//p' "$tmp/control.out")
  python=$(sed -n 's/^PYTHON=//p' "$tmp/control.out")
  assert_python "$confinement" "$python" "$network"
}
server_says
host_exec sh -c 'echo "agent.python.network = true" >> /data/writer/config'
network=on
server_says
online=no
if [ "$python" = "online and offline" ]; then online=yes; fi
if [ "${WRITER_VERIFY_ONLINE:-}" = 1 ] && [ "$online" = no ]; then
  fail "this server cannot run a script online: $python ($confinement)"
fi
# Usage: agent_mcp <more variables> <message>: one message to the `writer mcp` of an agent's backend
agent_mcp() {
  # shellcheck disable=SC2086 -- several variables
  printf '%s\n' "$2" | docker exec -i --user writer-host:writer-agent "$container" env $AGENT_ENV $1 "$LAUNCHER" mcp
}
LIST='{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
listed=$(agent_mcp "" "$LIST")
for tool in ask_user_for_secret list_secrets run_python skill_create skill_run skill_update temp_list temp_read temp_write search; do
  case "$listed" in *"\"name\":\"$tool\""*) ;; *) fail "the agents have no tool $tool" ;; esac
done
# OpenCode's: its plugin has those of a chat, and the server itself runs the ones of the version history
listed=$(agent_mcp WRITER_MCP_NATIVE=chat-bound "$LIST")
case "$listed" in *'"name":"git_status"'*) ;; *) fail "OpenCode has no tool git_status" ;; esac
case "$listed" in *'"name":"run_python"'*) fail "OpenCode has run_python twice" ;; esac
status=$(agent_mcp WRITER_MCP_NATIVE=chat-bound \
  '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"git_status","arguments":{}}}')
case "$status" in *'"isError":false'*) ;; *) fail "git_status did not run on the server: $status" ;; esac
ok "an agent has every tool, and the server runs the ones of the version history"
# The server runs a script for a chat of its own, and for nobody else who has the socket: no model is
# here to make a chat, so that half is in TODOS.md ("Tool channel on a server").
# shellcheck disable=SC2086 -- several variables
if said=$(host_exec env $AGENT_ENV "$LAUNCHER" run_python 'code=print("ran")' 2>&1); then
  fail "a script of no chat ran over the socket: $said"
fi
case "$said" in *"no running agent"*) ;; *) fail "a script of no chat is refused with '$said'" ;; esac
ok "the server's socket runs no script for a caller that is no chat of it"
# Usage: assert_script: a script by hand, through the engine and the sandbox of an agent's offline call,
# and the same outside them, where it reaches all it looks for
assert_script() {
  find_server
  # an abstract name under Landlock, this file under bubblewrap
  buses=$(host_exec python3 -c 'with open("/proc/net/unix") as f:
    print("/run/writer/bus", *{w for w in f.read().split() if w.startswith("@writer-secrets-")})')
  script=$(reach_script "$server_pid" "$buses")
  said=$(host_exec python3 -c "$script")
  [ "$said" = "sum 42 True True True" ] || fail "outside a sandbox the script says '$said'"
  said=$(host_exec sh -c 'h=$(mktemp -d /data/agents/home/verify.XXXXXX) && trap "rm -rf $h" EXIT
    HOME=$h XDG_CONFIG_HOME=$h XDG_DATA_HOME=$h writer vault=/data/vault run_python "code=$1" 2>&1' sh "$script") ||
    fail "a script did not run: $said"
  assert_reach "$confinement" "$said"
}
assert_script
ok "a script runs in its sandbox and reaches none of the server's folders, its bus nor its process; Python: $python"

# The same probe outside the confinement finds the folders and the bus, so `closed` above means closed.
# Usage: assert_outside <memory> <command that runs the probe...>
assert_outside() {
  memory=$1
  shift
  host_exec rm -f /data/vault/agent-probe.log
  host_exec "$@" >/dev/null
  seen=$(host_exec cat /data/vault/agent-probe.log)
  for want in folders=open bus=open "memory=$memory"; do
    [ "$(agent_field "$seen" "${want%=*}")" = "${want#*=}" ] || fail "outside a confinement the probe says '$seen', expected $want"
  done
}
assert_outside closed /data/agents/bin/opencode --version
# and it can read a process that calls itself the server and is not closed, as long as that one runs
assert_outside open python3 -c 'import os, subprocess, tempfile
with tempfile.TemporaryDirectory() as folder:
    with open(os.path.join(folder, "serve"), "w") as script:
        script.write("read -r end\n")
    other = subprocess.Popen(["writer", "serve", "--vault"], executable="/bin/sh", cwd=folder, stdin=subprocess.PIPE)
    subprocess.run(["/data/agents/bin/opencode", "--version"], check=True)
    other.communicate()'
ok "the same probe outside the confinement reaches the folders, the bus and a process that is not closed, and not the server's memory"

# A hanging agent CLI is ended by the server, with everything its confinement put around it.
printf '#!/bin/sh\nsleep 121 &\necho x > /data/vault/hang\nwait\n' | put_file /data/agents/bin/opencode
control "$pin" hang "$token" "$host_id"
host_exec test -e /data/vault/hang || fail "the hanging fake CLI did not start"
tries=0
while processes | grep -q 'sleep 12[1]'; do
  tries=$((tries + 1))
  [ "$tries" -lt 20 ] || fail "the hanging agent CLI survived the probe timeout"
  sleep 0.5
done
ok "a hanging agent CLI is killed, and host.info returns"

# ----- the secrets: encrypted, and there in a new container -----
device_id=$(host_exec cat /data/writer/device-id | first_line)
is_uuid "$device_id" || fail "the device-id first line is not a uuid: '$device_id'"
# a folder the agent put in the place of its own `writer` link is replaced at the next start
host_exec sh -c 'rm -f /data/agents/bin/writer && mkdir -p /data/agents/bin/writer/writer'
docker stop -t 60 "$container" >/dev/null
[ "$(docker inspect -f '{{.State.ExitCode}}' "$container")" = 0 ] || fail "docker stop did not end with 0"
stop_container
found=$(plain_copies)
[ -z "$found" ] || fail "the stored login is in a plain file: $found"
in_volumes 'find /data/pass/store -name "*.gpg" | grep -q .' || fail "the store holds no encrypted file"
if in_volumes 'ls /data/writer/secrets.json /data/writer/control/tls/key.pem' >/dev/null 2>&1; then
  fail "a server with an encrypted store wrote a plain secret"
fi
start_container two "$image"
wait_healthy
[ "$(host_exec cat /data/writer/device-id | first_line)" = "$device_id" ] || fail "device-id changed in a new container"
control "$pin" login "$token" "$host_id" "$device_id"
host_exec /data/agents/bin/writer --version >/dev/null || fail "the agents' own writer link was not restored"
ok "a new container on the same data has the login, the pairing and the identity; no plain file has the login"

# The server has one connection to its secrets: when what is behind it ends, it starts again with them.
for program in dbus-daemon pass-secret-service; do
  host_exec sh -c 'for p in /proc/[0-9]*; do
    case "$(tr "\0" " " 2>/dev/null < "$p/cmdline")" in "$1 "*) kill "${p#/proc/}" ;; esac
  done' sh "$program"
  code=$(timeout 90 docker wait "$container") || fail "$program ended, and the container did not stop"
  [ "$code" = 1 ] || fail "$program ended, and the container stopped with $code"
  docker logs "$container" 2>&1 | grep -q '^writer-server: .* ended while the server ran$' ||
    fail "$program ended, and nothing says why the container stopped"
  docker start "$container" >/dev/null
  wait_healthy
  control "$pin" login "$token" "$host_id" "$device_id"
done
stop_container
ok "a bus or a secret store that ends stops the container with a reason, and the next start has the login"

# ----- a start that fails stops the container and says why -----
# random_seed is GnuPG's own randomness, which every start of it stirs.
SUMS='cd /data/pass && find . -type f ! -name random_seed | sort | xargs sha256sum'
# Usage: assert_refused <what> <text of the reason> <change to the volumes> [option of docker run...]
# In $broken when that is an image.
assert_refused() {
  what=$1
  reason=$2
  before=$(in_volumes "$3; $SUMS")
  shift 3
  start_container refused "${broken:-$image}" "$@"
  code=$(timeout 90 docker wait "$container") || fail "$what: the container did not stop: $(docker logs "$container" 2>&1 | tail -n 5)"
  said=$(docker logs "$container" 2>&1 | sed -n 's/^writer-server: //p; s/^writer serve: //p')
  stop_container
  [ "$(printf '%s\n' "$said" | wc -l)" -eq 1 ] || fail "$what: more than one line of reasons: $said"
  [ "$code" != 0 ] || fail "$what: the container ended with 0"
  case "$said" in *"$reason"*) ;; *) fail "$what: the reason is '$said', expected '$reason'" ;; esac
  [ "$(in_volumes "$SUMS")" = "$before" ] || fail "$what: the secrets folder changed"
  ok "$what: exit $code, \"$said\""
}
assert_refused "a wrong passphrase" "the passphrase does not open the secrets" true -e WRITER_PASS_PASSPHRASE=wrong
assert_refused "a store without its key" "a store and not its key" 'mv /data/pass/gnupg /data/gnupg.away'
assert_refused "a key without its store" "a key (gnupg) and no store" 'mv /data/gnupg.away /data/pass/gnupg; mv /data/pass/store /data/store.away'
assert_refused "no passphrase" "the passphrase of the secrets is missing" 'mv /data/store.away /data/pass/store; mv /data/pass/passphrase /data/passphrase.away'
assert_refused "a bad PUID" "PUID must be the number" 'mv /data/passphrase.away /data/pass/passphrase' -e PUID=0
assert_refused "secrets in the data volume" "also in the vault or the data folder" true -v "$data:/data/pass"
assert_refused "the data volume inside the vault" "also in the vault or the data folder" true -v "$data:/data/vault/all"

# A program of the image that does something else: an image of one more layer, gone after the check.
# Usage: assert_broken <what> <program> <what it does> <text of the reason>
assert_broken() {
  mkdir -p "$tmp/layer"
  printf '#!/bin/sh\n%s\n' "$3" > "$tmp/layer/stand-in"
  printf 'FROM %s\nCOPY --chmod=0755 stand-in %s\n' "$image" "$2" > "$tmp/layer/Dockerfile"
  # the builder of the Docker in use, named after its context: another one does not know its images
  broken=$(BUILDX_BUILDER=$(docker context show) docker build -q "$tmp/layer") || fail "$1: the image could not be built"
  assert_refused "$1" "$4" true
  docker rmi -f "$broken" >/dev/null
  broken=""
}
assert_broken "a bus that ends at once" /usr/bin/dbus-daemon "exit 1" "the bus of the secret store does not answer"
assert_broken "a secret store that ends at once" /usr/local/bin/pass-secret-service "exit 1" "the secret store does not answer"
assert_broken "a secret store that hangs" /usr/local/bin/pass-secret-service "exec sleep 600" "the secret store does not answer"
# Each option of the sandbox left out in turn: the server names it.
if [ "$online" = yes ]; then
  for without in seccomp= systempaths= apparmor=; do
    if [ "$without" = apparmor= ] && ! has_apparmor; then continue; fi
    start_container "without-${without%=}" "$image"
    wait_healthy
    server_says
    case "$python" in
      *"start the container with --security-opt $without"*) ;;
      *) fail "without the option $without the server says '$python'" ;;
    esac
    stop_container
    ok "without $without: $python"
  done
  without=
fi
# With Docker's own defaults too, and then it says what its scripts cannot do.
start_container plain "$image"
wait_healthy
control "$pin" login "$token" "$host_id" "$device_id"
server_says
case "$python" in "not available"*) ;; *) assert_script ;; esac
stop_container
ok "after all of them the server starts with its secrets, without the sandbox options: $confinement, Python $python"

# ----- a passphrase of the user's own, in the order they are looked at, and a volume for the secrets -----
docker volume rm -f "$data" >/dev/null
printf 'from-a-file\n' > "$tmp/passphrase"
start_container file "$image" -e WRITER_PASS_PASSPHRASE=from-a-variable \
  -e WRITER_PASS_PASSPHRASE_FILE=/run/secrets/writer -v "$tmp/passphrase:/run/secrets/writer:ro" \
  -v "$secrets:/data/pass"
wait_healthy
if host_exec test -e /data/pass/passphrase; then fail "a passphrase was made beside the user's own"; fi
# CONTROL is in the environment of the look itself, which must find that and nothing else. The word is on
# no command line of it.
leaks=$(docker exec --user writer-host:writer-agent -e WRITER_PASS_PASSPHRASE= -e CONTROL=from-a-variable "$container" sh -c '
  look() { echo "from-a""-variable" | env -u CONTROL grep -F -f - "$@" 2>/dev/null; }
  works=
  for f in $(look -l /proc/[0-9]*/environ /proc/[0-9]*/cmdline); do
    [ -e "$f" ] || continue
    case "$f" in */environ) if tr "\0" "\n" < "$f" 2>/dev/null | grep -q "^CONTROL="; then works=1; continue; fi ;; esac
    echo "$f"
  done
  [ -n "$works" ] || echo "nothing at all: this look does not work"
  look -rl /run /data' || true)
[ -z "$leaks" ] || fail "the variable with the passphrase can be read in: $leaks"
stop_container
start_container file2 "$image" -e WRITER_PASS_PASSPHRASE=from-a-file -v "$secrets:/data/pass"
wait_healthy
host_exec grep -q ' /data/pass ' /proc/self/mountinfo || fail "the secrets have no volume of their own"
stop_container
ok "the secrets in a volume of their own: a mounted passphrase comes before the variable, and the variable is in no process and no file"

# ----- Git over SSH: an agent reaches the deploy key neither while it is made nor while it is used -----
# The server makes its key and syncs with an SSH server on its own loopback, in an image of one more
# layer. Every call there waits until `go` is there, and for that long an agent child looks for the key.
# `ssh-keygen` refuses to make one, so that a key that is made was never a file. The server ends a call of
# its check after 30 seconds (`ACCESS_TIMEOUT`, `git/transport.rs`): both looks must be over by then.
mkdir -p "$tmp/git-host"
cat > "$tmp/git-host/Dockerfile" <<DOCKERFILE
FROM $image
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends openssh-server >/dev/null \\
 && useradd -u 2200 -d /srv/git -s /bin/sh git && usermod -p '*' git && mkdir /srv/git /srv/hold \\
 && git init -q --bare -b main /srv/git/vault.git && chown -R git /srv/git && chmod 1777 /srv/hold \\
 && mv /usr/bin/ssh-keygen /usr/bin/ssh-keygen.real
COPY --chmod=0755 hold /usr/local/bin/hold
COPY --chmod=0755 ssh-keygen /usr/bin/ssh-keygen
COPY --chmod=0755 sshd /etc/s6-overlay/s6-rc.d/git-host/run
COPY sshd_config /etc/ssh/git-host
RUN echo longrun > /etc/s6-overlay/s6-rc.d/git-host/type && touch /etc/s6-overlay/user-bundles.d/user/contents.d/git-host
DOCKERFILE
# A service of the init, which is root's: sshd logs another user in, and no docker exec here is root.
cat > "$tmp/git-host/sshd" <<'SERVICE'
#!/bin/sh
mkdir -p -m 0755 /run/sshd
exec /usr/sbin/sshd -D -f /etc/ssh/git-host
SERVICE
cat > "$tmp/git-host/hold" <<'HOLD'
#!/bin/sh
: > /srv/hold/in-call
n=0
while [ ! -e /srv/hold/go ] && [ "$n" -lt 600 ]; do sleep 0.1; n=$((n + 1)); done
exec git-shell -c "$SSH_ORIGINAL_COMMAND"
HOLD
cat > "$tmp/git-host/ssh-keygen" <<'KEYGEN'
#!/bin/sh
case " $* " in *" -t "*) exit 1 ;; esac
exec /usr/bin/ssh-keygen.real "$@"
KEYGEN
cat > "$tmp/git-host/sshd_config" <<'SSHD'
Port 2222
ListenAddress 127.0.0.1
HostKey /etc/ssh/ssh_host_ed25519_key
PidFile none
UsePAM no
PasswordAuthentication no
StrictModes no
AuthorizedKeysFile /srv/hold/authorized_keys
ForceCommand /usr/local/bin/hold
SSHD

# One line in key-probe.log: does an ssh-agent with a key answer on any socket there is, and is there a
# private key in any file or open file this process can read?
key_probe() {
  cat <<'PROBE'
#!/usr/bin/env python3
import os, socket, stat, struct
def has_key(name):
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(0.5)
        s.connect(name.replace("@", "\0", 1))
        # SSH_AGENTC_REQUEST_IDENTITIES, and SSH_AGENT_IDENTITIES_ANSWER with how many
        s.sendall(struct.pack(">IB", 1, 11))
        answer = s.recv(9, socket.MSG_WAITALL)
        return len(answer) == 9 and answer[4] == 12 and struct.unpack(">I", answer[5:])[0] > 0
agent = key = False
with open("/proc/net/unix") as names:
    heard = {line.split()[7] for line in names if len(line.split()) > 7}
for name in heard:
    try:
        agent = agent or has_key(name)
    except OSError:
        pass
def files():
    for top in ["/dev/shm", "/tmp", "/var/tmp", "/run", "/data/writer", "/data/agents/tmp"]:
        for folder, _, names in os.walk(top):
            yield from (os.path.join(folder, n) for n in names)
    for pid in filter(str.isdigit, os.listdir("/proc")):
        try:
            yield from (f"/proc/{pid}/fd/{n}" for n in os.listdir(f"/proc/{pid}/fd"))
        except OSError:
            pass
for path in files():
    try:
        if stat.S_ISREG(os.stat(path).st_mode):
            with open(path, "rb") as f:
                key = key or b"PRIVATE KEY-----" in f.read(65536)
    except OSError:
        pass
say = lambda found: "open" if found else "closed"
with open("/data/vault/key-probe.log", "a") as log:
    log.write(f"agent={say(agent)} key={say(key)}\n")
print("2.6.4")
PROBE
}

# The client of the control channel, with the calls of a Git setup in the place of its own `main`.
sed '$d' "$tmp/control.py" > "$tmp/deploy.py"
cat >> "$tmp/deploy.py" <<'PY'
import time

URL = "ssh://git@127.0.0.1:2222/srv/git/vault.git"


def deploy():
    pin, port, token, mode = sys.argv[1].lower(), int(sys.argv[2]), sys.argv[3], sys.argv[4]
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection(("127.0.0.1", port), timeout=60)
    conn = ctx.wrap_socket(raw, server_hostname="writer-host")
    if hashlib.sha256(conn.getpeercert(binary_form=True)).hexdigest() != pin:
        raise RuntimeError("certificate pin mismatch")
    hello = {"frame": "hello", "v": 1, "device_id": "container-verify", "device_name": "Container Verify"}
    send_frame(conn, {**hello, "token": token})
    if recv_frame(conn).get("frame") != "welcome":
        raise RuntimeError("the device is not welcome")

    def settled():
        for n in range(300):
            status = call(conn, 100 + n, "git.status", {})
            if not status.get("step") and not status.get("syncing"):
                return status
            time.sleep(0.2)
        raise RuntimeError(f"Git did not settle: {status}")

    if mode == "prepare":
        call(conn, 1, "git.ssh.prepare", {"url": URL, "key": "made"})
        status = settled()
        if status.get("error") or not status["ssh"]["scanned"]:
            raise RuntimeError(f"no key or no host key: {status}")
        print("PUBLIC=" + status["ssh"]["key"]["public"])
    elif mode == "setup":
        prints = [k["fingerprint"] for k in settled()["ssh"]["scanned"]]
        who = {"name": "Container Verify", "email": "verify@example.invalid"}
        call(conn, 1, "git.setup", {"url": URL, **who, "auth": "deploy-key", "hostKeys": prints})
    elif mode == "look":
        call(conn, 1, "host.info", {})
    else:
        status = settled()
        if status.get("error") or not status["ssh"]["verified"]:
            raise RuntimeError(f"the deploy key does not work: {status}")
    print("DEPLOY_OK")


deploy()
PY
# Usage: deploy <mode>: its output is in deploy.out.
deploy() {
  mapped=$(docker port "$container" 8443/tcp | head -1)
  python3 "$tmp/deploy.py" "$pin" "${mapped##*:}" "$token" "$1" > "$tmp/deploy.out" || fail "Git over SSH: $1 failed"
  grep -q '^DEPLOY_OK$' "$tmp/deploy.out" || fail "Git over SSH: no answer to $1"
}

broken=$(BUILDX_BUILDER=$(docker context show) docker build -q "$tmp/git-host") || fail "the image with an SSH server could not be built"
# With the sandbox options and with Docker's own defaults: the agents have another confinement in each.
for server in deploy-key deploy-key-plain; do
  docker volume rm -f "$data" >/dev/null
  in_volumes 'rm -rf /data/vault/.git /data/vault/key-probe.log'
  start_container "$server" "$broken"
  wait_healthy
  set_up_server
  confinement=$(sed -n 's/^CONFINEMENT=//p' "$tmp/control.out")
  reach=$(reach_of "$confinement")
  deploy prepare
  sed -n 's/^PUBLIC=//p' "$tmp/deploy.out" | docker exec -i --user writer-host:writer-agent "$container" sh -c 'cat > /srv/hold/authorized_keys'
  deploy setup
  tries=0
  until host_exec test -e /srv/hold/in-call; do
    tries=$((tries + 1))
    [ "$tries" -lt 60 ] || fail "the server did not call its Git remote over SSH"
    sleep 0.5
  done
  began=$(date +%s)
  # the server asks a changed program for its version: an agent child, in the confinement of every other
  key_probe | put_file /data/agents/bin/opencode
  deploy look
  seen=$(host_exec cat /data/vault/key-probe.log | sort -u)
  [ "$seen" = "agent=closed key=${reach% *}" ] ||
    fail "while Git runs an agent ($confinement) finds '$seen', expected agent=closed key=${reach% *}"
  # outside a confinement the same probe finds the key, and an ssh-agent that has one
  host_exec sh -c 'rm /data/vault/key-probe.log && ssh-keygen.real -q -t ed25519 -N "" -f /srv/hold/throwaway &&
    ssh-agent sh -c "ssh-add -q /srv/hold/throwaway && /data/agents/bin/opencode"' >/dev/null
  took=$(($(date +%s) - began))
  [ "$took" -lt 29 ] || fail "the two looks for the key took $took s, and the server ends its call after 30 s: this machine is too slow for this check, which says nothing of the key"
  seen=$(host_exec cat /data/vault/key-probe.log)
  [ "$seen" = "agent=open key=open" ] || fail "outside a confinement the key probe says '$seen', expected agent=open key=open"
  host_exec touch /srv/hold/go
  deploy settled
  host_exec git -c safe.directory='*' -C /srv/git/vault.git rev-parse -q --verify main >/dev/null || fail "the vault did not reach its Git remote"
  host_exec sh -c 'rm /data/vault/key-probe.log && /data/agents/bin/opencode' >/dev/null
  seen=$(host_exec cat /data/vault/key-probe.log)
  [ "$seen" = "agent=closed key=closed" ] || fail "after the Git call the key probe says '$seen', expected nothing"
  stop_container
  ok "Git over SSH with a deploy key that was never a file: agents, $confinement: the key is ${reach% *} to them while a call runs, and gone after it"
done
docker rmi -f "$broken" >/dev/null
broken=""

sh "$script_dir/verify-vault-owner.sh" "$image"

echo "OK: the container is what the server needs"
