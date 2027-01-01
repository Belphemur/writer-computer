# Set up a server on another machine

Writer can run a server in Docker on a machine you own, such as a home server, and manage it from this computer. Writer runs `docker` here, and Docker carries each command to the other machine over SSH.

<!-- Facts are from SPECs/server-mode-spec.md sections 5.1, 5.2 and 5.4 and apps/desktop/features/server/ (rust/remote_setup.rs holds the checks and their messages). The setup dialog links here as "Set it up by hand" (web/components/remote-target.tsx): keep the slug. -->

## Let Writer do it

1. Open Settings > Server and click **Set up server**.
2. Choose **Another machine** and enter its host, your user there and the SSH port.
3. Click **Check and connect**.

Writer checks Docker on this computer, SSH to the machine, and Docker on that machine. Then it creates a Docker context, which is Docker's name for a machine it can control, and checks that it works. When a check fails, Writer says why and what to do. Fix it and check again.

Writer asks for the address only. It never asks for or stores a password or a key, and it never accepts a host key for you: its check fails on a machine your computer does not know, whatever your SSH settings say. After the check, Docker makes its own SSH connections, and those follow your SSH settings.

The rest of this page is the same setup by hand. The examples use the user `me` on a machine named `homeserver`.

## What you need

On the other machine:

- Docker Engine, running.
- An SSH server.
- A user who can run `docker` without `sudo`: a member of the `docker` group, or a user with rootless Docker. Members of the `docker` group have the same power as root on that machine.
- An x86_64 (amd64) processor. The Writer server image is made for it.
- Linux 6.18 or newer. `uname -r` shows the version. On an older one the server still runs, and its row in Settings > Server says what that changes.

On this computer:

- The `docker` command, from Docker Desktop or on its own.
- An SSH key that the other machine accepts for that user. If the key has a passphrase, add it to your SSH agent with `ssh-add`, because Writer cannot answer a prompt.

## 1. Connect once with SSH

```sh
ssh me@homeserver
```

The first time, SSH shows the machine's host key and asks if you trust it. Compare it with the machine's own key, then accept it. If SSH asks for a password, set up a key before you go on.

## 2. Check Docker on the machine

```sh
ssh me@homeserver docker version
```

You should see a Client part and a Server part. An error here is one to fix on the other machine.

## 3. Create the context

```sh
docker context create homeserver --docker "host=ssh://me@homeserver"
```

The first `homeserver` is the name you will pick in Writer. If SSH uses another port, put it in the address, as in `ssh://me@homeserver:2222`, or set it for that host in `~/.ssh/config`.

## 4. Check the context

```sh
docker context ls
docker --context homeserver info
```

The first command lists the new context. The second shows facts about the other machine, not about this computer.

## 5. Pick it in Writer

Open Settings > Server, click **Set up server** and pick the context under **Docker context**. Then fill in:

- **Vault folder**: a folder on the other machine, not on this computer. Leave it blank to start with an empty Docker volume there.
- **Bind address**: the address on the other machine where the server listens. `0.0.0.0` means all its networks. Use one of its own addresses, such as its VPN address, to listen only there.
- **Host address**: where this computer reaches the server, such as `homeserver:8443`.

## Reach the server

Once it runs, Writer connects to the server directly on its control port, not through SSH. The port is 8443 unless you change it in the setup. It must be open from this computer to the other machine: on your local network, or through a VPN. The connection is encrypted, and only paired computers are accepted.

## Sync the server with Git

After the server starts, the setup asks for its Git repository. For a server that runs, click **Git** in Settings > Server. Writer offers the repository your vault already uses. Leave it blank to keep the versions on the server only.

With a **deploy key**, the server makes its own key, which opens that one repository:

1. Click **Continue**. Writer shows the public half of the key.
2. Add it to the repository with write access. **Open deploy keys** opens the page. If you are signed in with `gh` or `fj` on this computer, Writer can add it for you.
3. Check the host keys. Writer lists each one and says whether your forge publishes it. If your forge publishes none, compare them yourself and click **Trust this key**. If one is not among the published keys, Writer asks you before it goes on.
4. Click **Check and sync**.

The private half stays on the server. With a **token**, use one that opens only this repository.

**Remove remote** stops the sync and forgets the key. The notes and versions stay on the server.

## Where the data is

The server's settings and the agents' own files are in a Docker volume on the other machine, named `writer-data`. Your notes are in the vault folder or volume you chose, on that machine too. The server runs as the owner of that folder, so your notes stay yours.

The logins, tokens and keys that Writer stores are encrypted. They are in that volume, or in the **Secrets folder** if you choose one in the setup. The passphrase is beside them, so a copy of the whole folder is enough to read them. Who has both has your secrets. That includes the deploy key, which opens the repository until you delete it on your forge.

Your notes and settings are not encrypted, nor is what an agent keeps in its own folder. They are as protected as that machine's disk, so turn on disk encryption there: LUKS on Linux, FileVault on a Mac, or your provider's volume encryption.

To choose the passphrase yourself, or to start the server without this computer, [use Docker Compose](/docs/server-with-docker-compose/).

## Update the server

When this computer has a newer Writer, a server that Writer set up shows **Update** in Settings > Server. Writer replaces the container and keeps the volumes and the pairing. If the new version does not start, Writer starts the old one again. If Writer was closed in the middle and the container is gone, **Start** makes it again, unless the server's data is not on that Docker machine or the server still answers from somewhere else.

An update is refused while an agent is working on that server: wait for the turn to finish, or stop it, then update.

Writer does not update a server you started yourself. It only tells you that a newer version exists, and a server with an image of your own shows no version line at all.

## If something fails

- **Docker not found**: install Docker on this computer. If Writer names the other machine, install it there.
- **The context is not in the list**: run `docker context ls`. If it is there, close the setup and open it again.
- **"may not use Docker"**: on the other machine, run `sudo usermod -aG docker me`, then log out and in again.
- **"Docker is not running"**, but it is: rootless Docker needs `DOCKER_HOST` set for SSH commands too, not only when you log in.
- **"did not answer through SSH"**: the connection ended while Docker used it. Check again, and if it stays, connect with `ssh me@homeserver` to see why.
- **"did not accept a key"**: run `ssh-add` here, and make sure your public key is allowed for that user on the other machine.
- **"does not know homeserver yet"**: run `ssh me@homeserver` once and accept the host key.
- **"is not the one this computer knows"**: the machine's host key changed, for example because it was installed again. First make sure it is the right machine. Then remove the old key with `ssh-keygen -R homeserver`, or with `ssh-keygen -R "[homeserver]:2222"` if SSH uses another port, and connect once with `ssh me@homeserver`. If your SSH config gives the machine another address or port, use the ones in SSH's own message.
- **The image is for x86_64**: the other machine has an ARM processor. Use an x86_64 machine.

## Remove it

In Settings > Server, click **Remove**. The volumes stay unless you tick **Delete volumes**. Then remove the context:

```sh
docker context rm homeserver
```
