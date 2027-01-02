# Phase 19: one list of MCP servers in Writer

State 2027-01-02: ADR accepted, lanes not started. Ledger row 27. Phase branch `feat/phase-19-writer-mcp-list`.

The contract is the ADR:
[keep one list of MCP servers in Writer, give it to both agents and send it to a server](../../../../docs/decisions/2027-01-02-keep-one-list-of-mcp-servers-in-writer-give-it-to-both-agents-and-send-it-to-a-server.md).
A lane's files, tests and "Removes" are in its Implementation Plan and are not copied here. Where this file and
the ADR differ, the ADR is right.

It is not `SPECs/custom-mcp-spec.md` (Writer as an MCP client with a tools palette).

## What the maintainer ruled (2027-01-02, their words)

They asked: "Are we able to use writer to add mcp to the desktop adn then send that setting and secret to the
server ?" The answer was no. They approved this shape:

> - One list in Writer: Settings > Agent > MCP servers, where you add a server once (name, URL or command, keys).
>   Keys go in Writer's secret store.
> - Given to both agents: Writer hands the list to Claude and OpenCode at launch through its own file, as the
>   server side already does. It never writes their config files.
> - Sent to the server as is: the same list and its secrets go over the existing mcp.set path. Because Writer
>   holds the values, nothing has to be retyped; today Claude's hidden values must be typed once.
> - Sign-in from Writer: the existing "Sign in" step would work for the desktop's own servers too.
>
> It also fixes two weak points of the current flow: the server's list going stale (Writer would know when its own
> list changed and could offer to resend), and the two agents having different servers.

- "Yes, new ADR and actually new phase of the same server mode, so update the skill and let's get that built".
- Servers that are in Claude Code or OpenCode already: "And yes import on request".

Everything else in the ADR was decided in auto mode and is marked so. A lane that wants to change one of those
says it in its report; it does not change it.

**For the maintainer, no lane waits for it:** Node (`npx`) in the server image. Until they say yes, no lane adds it.

## The lanes

| Lane | What                                                                                                                                            | Starts        | Needs      |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------------- | ------------- | ---------- |
| A    | The list, one switch, the launch of both agents on the desktop (Rust core)                                                                      | first         |            |
| E    | The line in the Matrix control room                                                                                                             | beside A      |            |
| B    | The page, the form, the import                                                                                                                  | after A       | A's types  |
| D    | The send to a server, "MCP servers changed"                                                                                                     | beside B      | A's types  |
| C    | The sign-in on the desktop                                                                                                                      | after B and D | both pages |
| End  | The container proof, the specs (`server-mode-spec.md` §5.2 step 6, §5.2.1; `native-agent-spec.md` §7.1; `opencode-backend-spec.md`), the router | last          | all        |

Lane A's first commit is the types and the command names alone, so that the briefs of B and D can quote them.
Its first step is the two fixtures of the same-name table. If a result is not what the ADR says, the lane stops
and reports: section 3 of the ADR rests on it.

## Rules for every brief

1. Quote the ADR's path, the lane's section and the base commit. Add "What this lane is not", with the files of
   the lanes beside it.
2. The lane's gate list is the ADR's "Gates of every lane", in full. It names the source-scanning tests: CI failed
   three times in phase 15 on a scan that a name filter had missed.
3. One blind review for each lane, with an adversarial pass: this phase moves keys, starts commands on the user's
   computer and opens sign-in pages. Then one fix pass.
4. No commit on the phase branch while lanes are open, documents included. What a lane owes goes to its report:
   the changelog line, `TODOS.md`, notes for the ADR. Agents never edit `CHANGELOG.md` or `TODOS.md`.
5. Merge only on a "CI gate" check that exists and is green. After a merge, run the scans again, and generate the
   bindings again: never merge them by hand.
6. At most three lanes that build at once; each in its own worktree, with the one shared target folder. End-to-end
   tests once, at the end of a lane.
7. The real `claude` and `opencode` run only in a temporary home, with the helpers of the fixtures (`k_common.py`,
   `gc_helpers.py`). Never the user's own setup, never their keychain.
8. Every command of an agent is a Python script; no pipes, no heredocs, no `curl`.
9. When A and C are both in, read the ADR's table of conflicts again: the keys in the environment and the sign-in
   are each right alone and must be right together.

## What to look for in review

- A chat with an empty list whose arguments, files or environment changed.
- An agent's own entry that runs because Writer's is off, missing a value or refused.
- A value or a full address in a page, an event, a log or a `Debug`.
- "Remove all" offered, or a send allowed, with an empty list.
- A second truth: a slot name, a switch or a "changed" worked out anywhere but in `agent/mcp_servers.rs`.
- A working chat that an edit cut off.
- A native dialog that opens twice, or whose yes acts on an entry that changed meanwhile.
- A sign-in that Claude lost without the question.
- A way around an organization's policy that blocks a server in Claude.
