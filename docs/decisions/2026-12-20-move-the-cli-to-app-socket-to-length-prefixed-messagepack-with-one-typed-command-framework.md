---
status: accepted
date: 2026-12-20
decision-makers: Writer maintainers
---

# Move the CLI-to-app socket to length-prefixed MessagePack with one typed command framework

## Context and Problem Statement

The `writer` CLI talks to the running app over a local, authenticated socket
([ADR 2026-11-18](2026-11-18-let-the-writer-cli-talk-to-the-running-app-over-a-local-authenticated-socket.md),
spec [`SPECs/writer-cli-spec.md`](../../SPECs/writer-cli-spec.md) "Talking to the running app"),
implemented in `apps/desktop/src-tauri/src/ipc/`. The wire is **newline-delimited JSON**:
`{"v":1,"id":"1","token":"…","cmd":"…","vault":"…","args":{…}}` and
`{"v":1,"id":"1","ok":true,"result":{…}}` or `{"ok":false,"error":{"code":"…","message":"…"}}`,
one request and one answer per connection, at most `MAX_MESSAGE_BYTES` = 1 MiB per line.

Today every message is described more than once, and arguments three times:

- `protocol.rs` has a hand-written `Request`/`request_json` pair, a `response_line` builder, and a
  pointer-walking `parse_response` reader; `shared/ipc-vectors.json` keeps the twins in sync.
- A command's arguments live in the CLI handler's `json!({...})` map, in the server handler's
  `only_args([...])` + `str_arg`/`bool_arg`/`line_arg` calls, and in `ToolBinding.keys` (the agent
  tool's argument list) — three descriptions that a contract test cannot see.
- `Call.args` is `serde_json::Map<String, Value>`, so a caller that holds structured data has to
  send it as a **JSON string inside JSON**: `skills:write` sends `files` as an escaped JSON object,
  which doubles the escaping of up to 256 KiB of file text inside the 1 MiB line limit
  (`protocol.rs:18-24`, `skills_store::MAX_WRITE_CALL_BYTES`).
- The CLI, the app, the `writer mcp` server and the in-app `DirectLink` are the **same binary**
  (`main.rs` multi-call dispatch) and share one crate — so a second schema layer would be pure
  duplication, not a boundary.

**Question:** can the socket carry a binary, self-describing format with one typed definition per
message and one polymorphic dispatch path, without keeping JSON, without a second schema layer, and
without dual-protocol code at any commit?

## Decision Drivers

- One source of truth per message and per command argument (DRY): typed Rust structs, not a JSON
  map, not a second IDL.
- Binary-safe payloads (raw bytes, embedded NULs/newlines) without escaping, and no JSON-in-JSON.
- Strict validation kept where it is today: unknown argument refused, required field refused,
  wrong type refused, one generic answer for admission failures.
- The same command must serve the socket, the in-app tools and agent tools (dynamic, schema-less
  input) — the two input shapes differ, the command and its validation must not be copied.
- No new server stack; keep the one-request-per-connection blocking client, the owner-only
  endpoint, the per-launch token, the per-command deadline and panic containment.
- Clean refusal across protocol versions, never tolerant guessing (the CLI ships inside the app,
  so version skew is a stale process, not a supported pairing).
- No dual JSON + MessagePack wire code path at any commit.
- Dependency hygiene: small, maintained, MIT/Apache, no build step, fits the existing serde/derive
  stack and the crate's MSRV (Rust 1.85+; toolchain is 1.99.1 today).

## Considered Options

1. **MessagePack (`rmp-serde` + `rmpv`) with a polymorphic typed command framework** — length-prefixed
   frames; one `Rpc` trait with associated `Args`/`Reply` types, one erased `Endpoint` adapter.
2. **CBOR (`ciborium`)** — same serde model, RFC standard, less popular in this stack.
3. **Positional binary formats (`postcard`, `bincode`)** — smallest, no self-description.
4. **Keep JSON, swap only the codec behind `Map<String, Value>`** — minimal change.
5. **gRPC + protobuf (`tonic` + `prost`)** — IDL, deadlines, streaming built in.
6. **Custom binary framing** — hand-rolled encoding.

## Decision Outcome

Chosen option: **1**.

### 1. Wire format

- **Frame**: a `u32` little-endian byte length followed by exactly one MessagePack value. No
  newline scanning, no escaping. The reader refuses a declared length over `MAX_MESSAGE_BYTES`
  **before** allocating its buffer (same 1 MiB cap; the limit is unchanged by this ADR).
- **Envelope**: one `Serialize + Deserialize` struct each:
  `Request { v, id, token, cmd, vault: Option<String>, routing: Routing, args: rmpv::Value }` and
  `Response { v, id, outcome: Result<rmpv::Value, Error> }` where `Error { code, message }`.
- **Named encoding**: every typed value goes through `rmp_serde::to_vec_named` so structs are
  MessagePack **maps with field names**, never positional arrays. (Verified in a scratch crate:
  `rmpv::ext::to_value` serializes structs positionally; it is **not** used for typed values.)
- **Encoding version**: `v = 1` for the MessagePack protocol. The JSON wire is removed, not
  versioned beside it: the previous JSON `v = 1` has no deployed external peer to keep working
  (the CLI is the same binary as the app), and a stale JSON client's first four bytes
  (`{"v":`) read as a length far over `MAX_MESSAGE_BYTES`, so its frame is refused (`too_large`)
  before anything is parsed. One version number, one wire.
- **Rules**: removing/renaming/retyping a field or a command, or changing an error code, bumps
  `v`. Adding an optional field to the envelope or a reply (`#[serde(default)]`) or a new command
  does not: a newer reader accepts the missing field and an older reader ignores the unknown reply
  field. Adding an argument to an existing command is a compatibility change and bumps `v` when
  older peers must accept it: every command's `Args` has `deny_unknown_fields`, so an older app
  refuses the new argument as `invalid_args` (`#[serde(default)]` only lets a newer reader accept
  a missing field from an older CLI).
- **Binary payloads**: byte fields use `serde_bytes` (`#[serde(with = "serde_bytes")]` or
  `serde_bytes::ByteBuf`) so they ride as MessagePack `bin`, not a `Vec<u64>` array. Verified: a
  `Vec<u8>` with `serde_bytes` produces a `Value::Binary` on the wire.
- **Shape records**: `shared/ipc-vectors.json` becomes the framing vectors: a few golden
  MessagePack hex frames per message shape (request, ok response, error response) plus round-trip
  cases. Old JSON vectors are deleted.

### 2. Polymorphic command framework (the DRY core)

One trait is what a command author writes; one trait is what the server, registry, MCP bridge and
CLI see. Nothing else decodes arguments or encodes replies.

```rust
/// The typed contract a command author writes once.
pub trait Rpc: Send + Sync + 'static {
    type Args: Serialize + DeserializeOwned + Send + 'static;
    type Reply: Serialize + Send + 'static;
    fn name(&self) -> &'static str;
    fn call(&self, ctx: Ctx, args: Self::Args) -> BoxFuture<'static, Result<Self::Reply, IpcError>>;
}

/// The ONE object-safe shape every caller (socket, in-app, MCP, CLI) dispatches through.
pub trait Endpoint: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn descriptor(&self) -> &'static CommandDescriptor; // timeout, vault rule, feature, tool bindings
    fn call_dyn(&self, ctx: Ctx, raw: rmpv::Value, origin: Origin)
        -> BoxFuture<'static, Result<rmpv::Value, IpcError>>;
}

/// The ONE adapter: decode args once, call the typed handler, encode the reply named.
pub struct Adapted<T: Rpc>(pub T, pub CommandDescriptor);

impl<T: Rpc> Endpoint for Adapted<T> {
    fn name(&self) -> &'static str { self.0.name() }
    fn descriptor(&self) -> &'static CommandDescriptor { &self.1 }
    fn call_dyn(&self, ctx: Ctx, raw: rmpv::Value, _origin: Origin)
        -> BoxFuture<'static, Result<rmpv::Value, IpcError>> {
        let args: T::Args = match rmpv::ext::from_value(raw) {
            Ok(a) => a,
            Err(e) => return boxed(async move { Err(IpcError::invalid_args(e.to_string())) }),
        };
        let fut = self.0.call(ctx, args);
        boxed(async move { fut.await.and_then(|reply| to_wire(&reply)) })
    }
}

/// Typed value -> dynamic MessagePack value, the one conversion: named encoding, never positional.
fn to_wire<T: Serialize>(value: &T) -> Result<rmpv::Value, IpcError> {
    let bytes = rmp_serde::to_vec_named(value).map_err(|_| IpcError::internal())?;
    rmp_serde::from_slice(&bytes).map_err(|_| IpcError::internal())
}
```

- **One command = one `Args` struct + one `Reply` struct** next to its `IpcCommand` entry (core in
  `ipc/commands.rs`; a feature in `features/<id>/rust/ipc.rs`). Both derive
  `Serialize + Deserialize`; `Args` carries `#[serde(deny_unknown_fields)]`, required fields stay
  required, optional fields get `#[serde(default)]` and `Option<T>`. Deserialization replaces
  `only_args`, `str_arg`, `bool_arg`, `line_arg` and the CLI's `json!` map.
- **Registry stays a static table**: `&'static [Adapted<T>]` (each `Adapted` is a `const`
  constructor over a unit struct + a `const CommandDescriptor`), erased to `&'static dyn Endpoint`
  — verified that a `static &[Cmd { endpoint: &'static dyn Endpoint }]` compiles, so nothing is
  allocated at startup and `Feature::ipc_commands` keeps its signature.
- **Dynamic input is a second input shape, not a second path**: `rmpv::ext::from_value` turns an
  agent tool's schema-less input into the same `T::Args`; validation is the one derive's.
- **`ToolBinding.keys` is derived, not declared**: a debug/contract test asserts each binding key
  is a field name of the command's `Args`. `with_agent_call`'s reserved-key injection
  (`chat`, `session`, `call`, `chat_key`) moves to the envelope's `routing: Routing` and the
  `only_args` reserved list is deleted. `call_digest` reads from `routing` + the typed args
  serialized to value.
- **Never add a second command-table style** for a new feature: contributing a socket command means
  one `Rpc` impl + one `Adapted` entry.

### 3. Backward compatibility policy

- The CLI (`writer`, `writer mcp`) and the socket server are built from the same `src-tauri` crate
  and ship in the same binary (`main.rs` multi-call dispatch). Skew only comes from a stale
  symlink or a long-lived process after an upgrade.
- `v` is checked right after `token`, exactly where it is checked today; a wrong `v` gets
  `unsupported_version`, an unparseable frame `bad_request`. No tolerant cross-version parsing.
- The CLI maps `unsupported_version` to a clear "Writer is running a different version of the
  protocol — restart the app" message rather than a decode error.
- Additive field/command changes stay on `v = 1`; anything breaking bumps `v`.

### Consequences

- Good: one definition per command argument and reply; the three descriptions of a command's
  arguments and the `Request`/`request_json`/`parse_response` twins collapse to one struct each.
- Good: binary-safe payloads; `skills:write`'s `files` becomes a `BTreeMap<String, String>` field
  instead of a JSON string inside JSON, so the double escaping disappears.
- Good: unknown/missing/typed argument validation is generated by serde, identical across socket,
  in-app tools and agent tools.
- Good: a smaller wire for the same data (measured 225 KB vs 300 KB for a 256 KiB text with quotes
  and newlines).
- Bad: two new crates (`rmp-serde`, `rmpv`), plus `serde_bytes`; `rmp-serde`'s manifest marks it
  "looking for maintainer" — mitigated by a codec confined to `ipc/protocol.rs`, version pin
  (`=1.3.1`), and a protocol that is ours.
- Bad: `rmpv` values are dynamic at the envelope boundary; the format itself does not enforce the
  schema — the typed structs do, and the contract test pins binding keys to struct fields.
- Neutral: `v = 1` is reused for the MessagePack wire (no v2); a stale JSON process is refused,
  not supported. `SPECs/writer-cli-spec.md`'s stale "64 KiB" protocol line is corrected to the
  real 1 MiB in the same change.

## Implementation Plan

- **Affected paths**:
  - `apps/desktop/src-tauri/Cargo.toml` — add `rmp-serde = "=1.3.1"`, `rmpv = { version = "=1.3.1", features = ["with-serde"] }`, `serde_bytes = "0.11"`. Remove `serde_json` only if no other module uses it (it does: the index, CLI output, etc. stay).
  - `apps/desktop/src-tauri/src/ipc/protocol.rs` — frame reader/writer (`u32` LE length + MessagePack), `Request`/`Response`/`Error`/`Routing` structs, `to_wire`/`from_wire`, `MAX_MESSAGE_BYTES` (unchanged 1 MiB), `VERSION = 1`. Delete `request_json`, `response_line`, `parse_request` JSON path, `parse_response` pointer walk.
  - `apps/desktop/src-tauri/src/ipc/registry.rs` — `Rpc`, `Endpoint`, `Adapted<T>`, `CommandDescriptor`; `Registry` holds `&'static dyn Endpoint`; keep `VaultRule`, `Origin`, `InAppCaller`, `Routed`, `call_digest` hooks.
  - `apps/desktop/src-tauri/src/ipc/server.rs` — `read_frame`/`write_frame`; dispatch through `Endpoint::call_dyn`; checks order unchanged (token → version → allowlist/feature → vault → deadline).
  - `apps/desktop/src-tauri/src/ipc/client.rs` — blocking client encodes one frame, reads one frame (unchanged timeouts and one-request-per-connection).
  - `apps/desktop/src-tauri/src/ipc/commands.rs` — core commands `status`, `open`, `reveal`, `active` as `Rpc` + `Args`/`Reply` structs.
  - `apps/desktop/src-tauri/src/cli/cmd_app.rs` — build typed `Args` for core commands; `with_agent_call` fills `Routing` instead of args; map `unsupported_version`.
  - `apps/desktop/features/{skills,git,excalidraw,python,agent}/rust/ipc.rs` (+ `cli.rs` where the CLI builds args) — each command as `Rpc` + `Args`/`Reply`; delete `only_args`/`str_arg` calls; `skills:write` `files` as `BTreeMap<String, String>`.
  - `apps/desktop/src-tauri/src/ipc/tests.rs`, `route_tests.rs`, `call_digest.rs` — port tests to frames and typed args; add the contract test pinning `ToolBinding.keys` to `Args` field names.
  - `apps/desktop/shared/ipc-vectors.json` — golden MessagePack frames + round trips; delete JSON vectors.
  - `SPECs/writer-cli-spec.md` — "Protocol" paragraph: MessagePack frames, 1 MiB, `v = 1`, named maps; correct stale 64 KiB.
  - `TODOS.md`, `CHANGELOG.md`; this ADR marked `accepted`; addendum on the 2026-11-18 socket ADR (partly superseded: protocol only).
- **Dependencies**: `rmp-serde = "=1.3.1"`, `rmpv = "=1.3.1"` (`with-serde`), `serde_bytes = "0.11"`. MSRV 1.85 (crate builds with 1.99.1); MIT.
- **Patterns to follow**: one registry of static descriptors (`ipc/commands.rs` + `Feature::ipc_commands`); shared vectors pinning both ends; `IpcError::invalid_args` for shape errors; `vault_ops::confine` via `Call::confine_existing`; per-command `timeout`; panic containment in `Dispatcher::dispatch`; `commands::blocking` for disk work.
- **Patterns to avoid**: a second command table or a `match` on command name; `rmpv::ext::to_value` for typed values (positional); any JSON encode/decode left on this socket; dual JSON+MessagePack branches; tolerant `v` fallback; `Vec<u8>` without `serde_bytes`; adding arguments to `only_args` reserved list instead of `Routing`.
- **Configuration**: none (no setting, no env var).
- **Migration steps** (no dual wire at any commit):
  1. One commit: add the codec, frame reader/writer, envelope structs, `Rpc`/`Endpoint`/`Adapted`; convert core commands; delete the JSON encode/decode and old vectors. Tests and vectors move in the same commit.
  2. One commit per feature (skills, git, excalidraw, python, agent): convert its commands to `Rpc` + `Args`/`Reply`, delete the hand validation and CLI `json!` maps.
  3. Move reserved routing keys into `Routing`; delete `only_args`'s reserved list and `with_agent_call`'s arg injection; add the binding-keys contract test.
  4. Update the spec, ADR status, addendum, `CHANGELOG.md`, `TODOS.md`.

### Verification

- [ ] `cargo test` in `apps/desktop/src-tauri` passes with the frame vectors and every ported `ipc` test; `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` clean.
- [ ] No `serde_json` encode/decode remains on this socket (the frame envelope and each command's `Args`/`Reply`); the window bridge (`host`/`bridge`/`commands`) and the canonical call digest JSON are different channels, and no `rmpv::ext::to_value` is called on a typed message; `rmp_serde::to_vec_named` is the only encoder in `protocol.rs`.
- [ ] `ipc-vectors.json` holds golden MessagePack frames; a test decodes each and round-trips request/ok/error exactly; a JSON line is refused (`too_large`) and a wrong `v` is refused (`unsupported_version`).
- [ ] A frame whose declared length exceeds `MAX_MESSAGE_BYTES` is refused before allocation; a 1 MiB-exact frame is accepted.
- [ ] Every socket command's `Args` has `deny_unknown_fields`; a test sends an unknown field and gets `invalid_args`; a missing required field is `invalid_args`.
- [ ] `skills:write` with a multi-file `files` map round-trips and is not double-escaped (assert the wire frame size and the decoded map); `serde_bytes` binary capability is pinned by the synthetic `Blob` test (no production field carries bytes yet).
- [ ] Each `ToolBinding.keys` entry is a field of its command's `Args` (one contract test fails on drift).
- [ ] The registry is `&'static` (no runtime allocation in the table); `Endpoint::call_dyn` serves socket, in-app and tool calls through `Adapted<T>` only.
- [ ] `writer status`, `open`, `reveal`, `active` and one feature command (`git:sync`) work against the app; a new CLI talking to an older JSON app reports the protocol version mismatch and asks to restart the app (an older CLI talking to the new app cannot decode the MessagePack refusal).

## Pros and Cons of the Options

### 1. MessagePack (`rmp-serde` + `rmpv`) with one typed framework

- Good, because serde derive carries the existing struct style; named maps self-describe, so fields can be added and inspected.
- Good, because binary payloads are native (`bin`), no escaping, no JSON-in-JSON; measured 225 KB vs 300 KB on a 256 KiB text.
- Good, because the polymorphic `Rpc`/`Endpoint` keeps one decode/encode path for socket, in-app and dynamic tool input.
- Bad, because `rmp-serde` is marked "looking for maintainer" (repo pushed 2025-12-23, 1.4k stars, 38M recent downloads; one 2022 advisory fixed in 1.1.1); mitigated by pinning and a one-module codec seam.
- Bad, because the format is schema-less at the envelope (`rmpv::Value`); schema enforcement is the typed structs + contract test.

### 2. CBOR (`ciborium`)

- Good, because RFC 8949, serde support, self-describing.
- Bad, because none: slightly less common in this stack and its release cadence is slower (0.2.2 Jan 2024); no gain over MessagePack for this data.

### 3. Positional binary (`postcard`, `bincode`)

- Good, because smallest and fastest, zero overhead.
- Bad, because not self-describing: a field addition breaks every peer, and dynamic agent input cannot be decoded without the schema — forces versioned twin structs and cannot serve the tool path cleanly.

### 4. Keep JSON, swap codec behind `Map<String, Value>`

- Good, because tiny change.
- Bad, because it fixes none of the duplication: the three arg descriptions and the request/response twins remain, and JSON-in-JSON stays.

### 5. gRPC + protobuf (`tonic` + `prost`)

- Good, because an IDL, evolution rules, deadlines, streaming out of the box.
- Bad, because a `.proto` duplicates the types already shared in the crate (DRY loss); a second stack (hyper/h2/tower + codegen); no first-class Windows named-pipe transport; dynamic tool input still needs `Struct`; there is no server→client push on this socket today (cards already block-request), so streaming is unused.

### 6. Custom binary framing

- Good, because no dependency.
- Bad, because it recreates a serializer by hand, and every reader/writer pair becomes another twin to maintain.

## More Information

- Partly supersedes the protocol point (3) of [ADR 2026-11-18 "Let the writer CLI talk to the running app over a local, authenticated socket"](2026-11-18-let-the-writer-cli-talk-to-the-running-app-over-a-local-authenticated-socket.md). The endpoint, token, allowlist, vault confinement, deadlines, panic containment, logging rules and non-goals of that ADR stand. That ADR's status records `superseded by 2026-12-20 ADR (protocol point only)`; the rest stands.
- Codec facts verified in a scratch crate against `rmp-serde 1.3.1`, `rmpv 1.3.1`, `serde_bytes 0.11`: named encoding puts field names on the wire; `deny_unknown_fields` refuses extras; `serde_bytes` yields `Value::Binary`; `rmpv::ext::to_value` is positional and is not used for typed messages; a static `&[Cmd { endpoint: &'static dyn Endpoint }]` table compiles.
- Library survey (Brave search + crates.io/GitHub metadata, 2026-12-20): `rmp-serde` 1.3.1 (2025-12-23, ~38M recent downloads, MIT, repo `3Hren/msgpack-rust` 1.4k★, open "Maintainer wanted" issue #255), `rmpv` 1.3.1, `ciborium` 0.2.2 (2024-01-24), `postcard` 2.0.0-rc.5, `bincode` 3.0.0 (repo archived), `serde_cbor` unmaintained (RUSTSEC-2021-0127).
- Revisit if `rmp-serde` goes unmaintained/unpatched (a `ciborium` swap stays inside `ipc/protocol.rs`), or if streaming/subscriptions become a real requirement on this socket.
