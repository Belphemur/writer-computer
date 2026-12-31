# Use OpenCode in Writer

Writer's agent pane can chat with [OpenCode](https://opencode.ai) as well as Claude Code. Each chat has one agent, picked when you start it.

<!-- Facts are from SPECs/opencode-backend-spec.md and apps/desktop/features/opencode/. -->

## Requirements

- `opencode` 2.7.0 or newer, installed. Writer follows the latest OpenCode release and asks you to update an older one. Writer looks on your `PATH`, your login shell's `PATH` and the usual install folders. If it isn't found, the card in the pane has **Choose binary…**.
- A provider you signed in to once in a terminal: run `opencode auth login`. Writer never reads your credentials. With no login, a send fails with "Connect a provider".

With OpenCode missing or switched off, Writer looks and works as before.

## Start a chat

With two agents usable, the pane's empty state lets you pick one for the new chat. In Settings > Agent, **Make default** on an agent's tab sets the one a new chat starts on; the default's tab is marked. A chat keeps its agent.

## Your OpenCode config

Your global OpenCode config applies: providers and logins, instructions, skills and plugins. Writer adds its own tools (the note tools) and roles (an explorer and a worker) on top, and ignores an `opencode.json` or `.opencode/` folder in the vault.

- MCP servers: off until you switch them on in Settings > Agent > OpenCode (MCP servers). `writer` is always on. A switch applies at once and restarts the servers.
- Agents: your global OpenCode agents are disabled in Writer.
- Permissions: global allows do not apply; Writer asks as in its permission modes.
- Plugins run with your account rights and are not sandboxed.
- If your config sets an MCP policy (`mcp.use`), Writer uses its own config only and Settings says so.
- Providers: a switch per provider in the models table turns it off for Writer.

## Models

Settings > Agent > OpenCode lists the models your providers offer, with prices. Pick a provider tab (All shows every model), narrow with the Enabled and Free chips, or search; they combine. Switch a model off and it leaves the chat's model picker. Reasoning effort, when a model has levels, is in the chat's model chip.

With two or more agents ready, the chip next to the model chip picks the chat's agent until you send the first message. After that it is locked; choose another agent there for "New chat with …". The model menu has a search when the list is long, and groups models by provider.

Three tier models set what sub-agents and automatic chat titles use. Blank means the chat's own model.

## Permission modes

- **Ask before edit**: every edit, shell command and web request asks first. Reading is free.
- **Auto-edit files**: edits in the chat's own session go through; shell commands still ask.
- **Plan only**: read-only. The agent can read, search your vault and the web, and ask you questions. Each web page it opens asks first. It writes nothing in your vault and runs no shell.
- **Auto**: accepts everything the agent asks for, like OpenCode's own auto: edits, commands, web requests and deletes included. You are still asked when it creates or changes a skill, runs a skill that changed, or runs Python online or with one of your secrets.
- **Don't ask**: works like Ask before edit.

A web request that sends something says so on its card (`POST https://…`). A page can redirect: the card shows the address the agent asked for. Creating a Git worktree runs your project's start command, so outside Auto it always has its own card.

"Always allow" on a card saves an OpenCode rule for the vault's project. For a web request it covers the whole site. The same list is in Settings > Agent > OpenCode, where you can remove a rule.

## Limits

- A sub-agent's edits ask in Ask before edit. In Auto-edit files only a worker's edits inside the vault go through; any other request asks. In Auto they all go through.
- A shell command you approve runs with your full account rights and can reach OpenCode's local server and its password. Read each command.
- Rejecting a request ends the turn.
- Your own `agent.allowed-tools` and `agent.disallowed-tools` apply to Claude only.
- Effort levels none and minimal can't be picked.
- A skills folder that links outside the vault is left out.
- OpenCode keeps its own copy: chats appear in your other OpenCode clients, and saved rules and shell output stay in its data folder. Deleting a chat in Writer deletes its OpenCode session; archiving keeps it.
