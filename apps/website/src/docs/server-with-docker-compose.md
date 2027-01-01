# Run a server with Docker Compose

Writer can set up its server for you, in Settings > Server. If you prefer to start it yourself, beside your other containers, use the Compose file on this page. It makes the same container.

<!-- Facts are from SPECs/server-mode-spec.md sections 5.1 and 5.4, packaging/docker/compose.yaml (which links here: keep the slug; a test compares it with what the desktop runs) and packaging/docker/rootfs/usr/local/lib/writer-server/init. -->

## What you need

- A machine with Docker Engine and Docker Compose, and an x86_64 (amd64) processor.
- Linux 6.18 or newer on that machine. `uname -r` shows the version. On an older one the server still runs, with a weaker wall around the agents, and its row in Settings > Server says so.
- A folder with your notes there, or an empty one.

## Start it

1. Make a folder for the server, and put [`compose.yaml`](https://github.com/Belphemur/writer-computer/blob/writer-computer-agents/packaging/docker/compose.yaml) and [`seccomp.json`](https://github.com/Belphemur/writer-computer/blob/writer-computer-agents/packaging/docker/seccomp.json) in it.
2. In that file, set `image` to the version of your Writer app, and `source: ./vault` to the folder with your notes. The folder must exist.
3. Start it:

```sh
docker compose up -d
```

To accept connections from that machine only, change the port line to `127.0.0.1:8443:8443`.

## Pair your computer

On the machine of the server:

```sh
docker compose exec --user writer-host:writer-agent \
  -e WRITER_PASS_PASSPHRASE= writer \
  writer serve pair --data-dir /data/writer
```

It prints one line. In Writer, open Settings > Server, click **Connect to a server**, and enter the server's address, such as `homeserver:8443`, and that line. The code in it works once and for a short time.

## What goes where

| In the container | What it is                                    | In the file                                             |
| ---------------- | --------------------------------------------- | ------------------------------------------------------- |
| `/data/vault`    | Your notes                                    | A folder of yours                                       |
| `/data`          | The settings, and the agents with their files | The volume `writer-data`                                |
| `/data/pass`     | The secrets, encrypted, with their key        | In `writer-data`, or a folder of yours if you mount one |

The server runs as the owner of the notes folder, or as user 1000 when that is root. To choose another user, set `PUID` and `PGID` to its numbers. Files in the notes folder that belong to somebody else become the server's user's at each start. Files that are already that user's are not touched, so a new `PGID` alone does not change the group of your notes.

The secrets need a folder of their own: a server whose secrets folder is also in the notes or in `writer-data` does not start.

## The secrets

The server keeps logins, tokens and keys encrypted. At its first start it makes a passphrase and keeps it beside them, in a file named `passphrase` that only root can read. So a copy of the whole secrets folder is enough to read the secrets.

To keep the two apart, give the server a passphrase of your own:

1. Write it on the first line of a file, such as `passphrase.txt`.
2. In `compose.yaml`, remove the `#` from the `WRITER_PASS_PASSPHRASE_FILE` line and from both `secrets` parts.

Do this before the first start: a server that already has secrets opens them only with the passphrase they were made with. Without the passphrase or the key, nobody can read the secrets, Writer included. Keep a copy.

Do not put the passphrase itself in `environment`. Docker shows those values to everybody who may use Docker on that machine.

## The wall around each agent

Each agent, and each Python script it writes, is kept out of the server's own folders and secrets. The Compose file uses bubblewrap for that, as Writer's own setup does. What you get otherwise depends on the machine:

| What the machine allows              | What the server uses                                                                                                                                                                                                 |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The `security_opt` lines of the file | bubblewrap: the agent does not see those folders at all                                                                                                                                                              |
| Docker's own settings                | Landlock: the system refuses those folders and the secret store. An agent can still reach the program that holds the key of the secrets, and make it forget the key until the next start. It cannot read the secrets |
| No Landlock                          | Writer's check of the agent's commands only                                                                                                                                                                          |

The server's row in Settings > Server says which one it is, and what Python scripts can do. Scripts reach the internet only with bubblewrap, and only once you turn that on for Python. The `security_opt` lines of the file allow bubblewrap:

- `seccomp=./seccomp.json` is Docker's own list of allowed system calls, with the seven that make a sandbox.
- `systempaths=unconfined` shows the container all of `/proc`. The sandbox needs that to make a `/proc` of its own.
- `apparmor=unconfined` is needed on Debian and Ubuntu only, where Docker's AppArmor profile refuses every mount.

These lines loosen Docker's own wall around the container a little, in exchange for a wall inside it, around each agent and script. If you do not want that, remove them. The table says what is left: with Landlock, scripts run offline only. Without Landlock, no script runs.

## Update

Set `image` to the new version. If your `compose.yaml` has no `security_opt` lines, it is from before scripts had a sandbox: add the three lines of the current file, and put [seccomp.json](https://github.com/Belphemur/writer-computer/blob/writer-computer-agents/packaging/docker/seccomp.json) beside it. Then:

```sh
docker compose pull
docker compose up -d
```

The notes, the settings, the secrets and the pairing stay. Writer does not update a server you started yourself. It only tells you that a newer version exists.

## Back up

Stop the server first with `docker compose stop`. Then copy the notes folder, the volume `writer-data`, and the secrets folder and the passphrase if you keep them apart.

## If it does not start

```sh
docker compose logs writer
```

The last line that starts with `writer-server:` is the reason:

- **"the vault folder is not writable by the server"**: mount it read-write, and set `PUID` and `PGID` to its owner.
- **"the passphrase does not open the secrets"**: give the one the secrets were made with.
- **"the secrets folder is also in the vault or the data folder"**: mount another folder at `/data/pass`.
- **"a store and not its key"** or **"a key (gnupg) and no store"**: half of the secrets folder is missing. Put it back from your backup. Empty the folder only if you want to start without secrets.
