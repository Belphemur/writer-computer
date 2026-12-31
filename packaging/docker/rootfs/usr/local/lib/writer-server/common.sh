# What every script of the image shares: where things are, how a program is started as the server's
# user, and how a start is refused. Sourced, never run.
set -eu
umask 077
cd /
# Docker gives the health check every `-e` variable again. No program of the server's user may have this
# one, not even for the moment it takes to become that user.
unset WRITER_PASS_PASSPHRASE

# The system's folders and no other, whatever `docker run -e PATH` says: root's, so no agent can put a
# program there. It is the PATH of the server and of the `git` and `ssh` it starts. The agents get
# their own folder of programs (/data/agents/bin) from the server, in front of these.
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# Root's own, gone with the container: the passphrase, the address of the bus, the variables of the
# services. No program of the server's user can list it.
STATE=/run/writer-server
# The user's, kept from its agents (`--protect`): the socket of the session bus.
PRIVATE=/run/writer
# The secrets: the key (gnupg/), the store of `pass` (store/), and the passphrase when it is made here.
SECRETS=/data/pass
# A deploy key the user mounts, in a folder that `init` closes to all but root.
GIT_KEY=/run/writer-mounts/git-key
# There from before the first key is made until the store is whole: such a folder holds no secret yet.
UNFINISHED="$SECRETS/.unfinished"

# The start of a command line that runs a program as the server's user: its two ids, no other group,
# no capability and none to gain. The variables are the script's to choose.
AS_USER="setpriv --reuid=writer-host --regid=writer-agent --clear-groups --no-new-privs --bounding-set=-all --inh-caps=-all"
# The same for GnuPG and `pass`, which look for the key and the store in their own variables.
AS_KEEPER="$AS_USER env -i PATH=$PATH HOME=$SECRETS GNUPGHOME=$SECRETS/gnupg PASSWORD_STORE_DIR=$SECRETS/store"

# The desktop shows the last `writer-server: ` line as the reason a server did not start. A service
# that refused is not started again and the container stops (`finish`).
refuse() {
  trap - EXIT
  echo "writer-server: $1" >&2
  mkdir -p "$STATE"
  : > "$STATE/refused"
  exit 1
}

# Stops the container; `docker run` ends with this exit code.
stop_container() {
  echo "$1" > /run/s6-linux-init-container-results/exitcode
  /run/s6/basedir/bin/halt
}

# Asks the bus of the secret store, as the server's user. A bus that hangs is one that does not answer.
# Usage: ask_bus <method> [argument]
ask_bus() {
  method=$1
  shift
  $AS_USER env -i PATH="$PATH" DBUS_SESSION_BUS_ADDRESS="$(cat "$STATE/bus")" timeout -k 1 2 \
    dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus \
    "org.freedesktop.DBus.$method" "$@" >/dev/null 2>&1
}

# Tells s6 that a service is ready (its file 3) once the bus answers a question. After 30 seconds without
# that it stops the container, for s6 starts a service that ends again and again, and waits for ever for
# one that hangs. It runs beside the service, which the script that calls this becomes.
# Usage: ready_when <service> <why it cannot start> <method> [argument]
ready_when() {
  service=$1
  why=$2
  shift 2
  ( (
    end=$(($(date +%s) + 30))
    until ask_bus "$@"; do
      # an earlier start of the service, or the other one, has said it
      if [ -e "$STATE/refused" ]; then exit 1; fi
      if [ "$(date +%s)" -ge "$end" ]; then
        ( refuse "$why" ) || true
        # it may hang, and the halt waits until this start has failed: then `finish` says so
        /command/s6-svc -k "/run/service/$service" || true
        stop_container 1
        exit 1
      fi
      sleep 0.2
    done
    echo >&3
  ) & )
}
