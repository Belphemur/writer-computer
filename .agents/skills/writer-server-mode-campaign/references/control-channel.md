# Control channel (desktop ↔ host) — review-round pitfalls

Rules for `apps/desktop/src-tauri/src/control/*` (`protocol`, `tls`, `identity`, `pairing`,
`devices`, `server`, `client`, `commands`), `serve/secrets.rs` (`FileBackend`), `serve/cli.rs`
(`writer serve pair`, control thread wiring), the shared `ipc/protocol.rs` codec and
`Host::declared_host_secrets()`. Contract: `SPECs/server-mode-spec.md` §4.

## Process model: cross-process, not just multi-thread

- `writer serve pair` runs as a separate process against the same `--data-dir` as a running
  `writer serve`. Every check-then-write over shared files (`control/identity`, `control/tls/*`,
  `pairing.json`, `devices.json`, `secrets.json`) needs a CROSS-PROCESS guard — a process-local
  `Mutex`/`OnceLock` silently loses to the other process.
- Identity creation (`identity::load_or_create`): the lock must be ownership-safe and crash-safe —
  do NOT use a marker file with an mtime-stale reclaim: stat-then-unlink is a TOCTOU (two
  contenders both see the stale marker, P removes it and creates a fresh lock, Q's already-decided
  `remove_file` unlinks P's fresh lock, both generate and interleave key/cert/identity writes → a
  mixed set and two different pins). Use a kernel-released advisory lock on a plain
  `control/.identity.lock` file (`OpenOptions::create(true).write(true)` + `File::try_lock`,
  std 1.89+; the OS drops it when the process dies, so there is no staleness logic to race) with a
  bounded poll loop and the `read_existing` re-check under the lock; or, if a marker is
  unavoidable, reclaim by tombstone rename (rename → stat the tombstone → restore if fresh). A
  complete identity loads lock-free; the loser re-loads the winner's identity; write key, cert and
  `identity.json` all before releasing the lock; a partial/corrupt/symlinked identity still fails
  closed (never rotates).
- Pairing consumption (`pairing::verify_and_consume`): claim `pairing.json` by atomic rename to a
  unique claimed name, verify the CLAIMED content, delete only that claimed file on success; on
  wrong/expired/malformed restore it without clobbering a newer `pairing.json` (issue replaces the
  file atomically temp+rename, so an unconditional `remove_file(&path)` after the read deletes a
  newly issued code). Verify-not-consume first, consume last.
- Pairing is ONE atomic unit: verify code without consuming → check the device store/cap
  (clear `Unavailable("too many paired devices")`, not a swallowed generic) → add the device →
  then consume the code. On any add failure restore the claimed code. Replacing an already-paired
  device id at the cap is allowed (it does not grow the count).
- A crash between claim and commit/restore leaves `pairing.json.claimed.<uuid>` forever: sweep
  claimed files older than the pairing TTL in `issue` (and `claim`), best-effort. Backdate mtimes
  in the test with `File::set_times`/`FileTimes` (std, no dependency).
- Devices store: one mutex + atomic write; cap 64 with a clear error, no eviction.

## Generic refusal surface (pre-auth)

- After TLS every pairing/auth failure is the single generic `unauthorized()`: wrong/unknown token,
  wrong/malformed/expired/reused pair code, invalid `device_id` on a pair `Hello`, and device-store
  read failure during auth. Only `unsupported_version` and pre-decode framing errors
  (`too_large`/`bad_request`) stay distinct. Log the concrete reason server-side on target `control`
  without secrets or paths. A failure AFTER a valid code (cap, store write) may be a specific
  `Unavailable`/`Internal`; qualify spec §4.1's "pre-auth failures are one generic `Reply` error"
  sentence to say exactly this.
- Per-peer throttling is spec-mandated: key failures by peer IP with a 1-minute window, close/refuse
  at ≥5 failed pair/auth attempts, clear on success, prune old entries and bound the map. Make it a
  pure `Throttle` type with unit tests (4 ok, 5th blocks, window roll, cap eviction). Count the
  failure BEFORE writing the refusal (`record_failure` then `send_error`): writing first leaves a
  window where a fast reconnect is accepted while the 5th failure is not yet counted. Route EVERY
  pre-auth refusal through that one helper: a first frame that is not `Hello` and a malformed-`Hello`
  shape refusal sent with a bare `send_error` never count toward the 5-failure bound (the invariant
  is per pre-auth path, not only per credential guess). State explicitly whether framing errors
  before auth (`too_large`/`bad_request`) are counted too, and keep code and report consistent.

## Command surface and session lifecycle

- `devices.revoke` is idempotent (`{}` whether or not the id existed). A successful revoke must
  terminate that device's open authenticated session, and the session must be bound to the
  CREDENTIAL it authenticated with — keep the authenticated `token_hash` beside `device_id` and
  re-check `(device_id, token_hash)` before EVERY post-auth frame (Ping and Subscribe included,
  not only `Call`): a revoked peer that only pings otherwise keeps its connection alive, and
  revoke + re-pair the same `device_id` (allowed, incl. replace-at-cap) revives the old session.
  Mismatch → `unauthorized` + close; store read error → `internal` + close.
- `Hello::auth` shape violation (both/neither/empty credential) is `invalid_args`, not
  `bad_request`; auth-failure outcomes stay `unauthorized`. Match PRESENCE first, then refuse any
  empty value: filtering empties before the presence match accepts `token: Some("")` plus a valid
  `pair_code` (or vice versa).
- Never echo unbounded client text (`Subscribe.topic`) into a refusal message — fixed string.
- Replies/errors never echo request args or secrets back.

## Client and protocol hygiene

- Client wait loops (`call`, `ping`, `subscribe`) need ONE overall deadline: a per-`read` timeout
  resets on every `Ping`/ignored frame and a chatty host keeps the call alive forever. Wrap the
  loop in a single `timeout(self.timeout, …)` or track an `Instant` deadline and pass the remaining
  time to each read.
- Credential/argument-carrying frames (`Hello`, `PairIssued`, `Call`, `Ask`, `Reply`, `Connected`)
  must not rely on derived `Debug`: manual `Debug` that redacts tokens/codes/args, pinned by a
  sentinel test (`format!("{:?}", …)` must not contain the sentinel). Grep EVERY
  `#[derive(… Debug …)]` in `control/` for a secret field too: `ControlIdentity`/`GeneratedCert`
  hold `key_pem`/`key_der` and `IssuedPairing` holds `code` — they need a redacted `Debug` (or
  none) as well, not just the protocol frames.
- Stray/answer frames after auth (`Reply`, `Unsubscribe`, `Pong`, `Event`) are harmless no-ops,
  not `bad_request` + close: the client answers a host `Ping` with `Pong`, so the server rejecting
  `Pong` breaks the symmetry and tears a session down. Keep `bad_request` for undecodable frames.
- Framing: cap checked on the declared `u32` before allocation (4 MiB), zero length refused,
  trailing bytes refused, every payload struct `deny_unknown_fields`.
- **A parser that promises fail-closed inspects the whole input**: `tls::pem_decode` broke out of
  its loop at the `END` line and never read the remaining lines, so trailing garbage or a second
  PEM block was accepted while the doc said anything around the block is an error. After the closing
  marker drain the iterator and error on any remaining non-empty line; test trailing garbage, a
  second block, a foreign label after `END`, an unclosed block, bad base64 and both labels
  (`CERTIFICATE`, `PRIVATE KEY`).

- **A client-local "the host answered" flag set per call site drifts — put it in one decoder-level helper.** A `ControlError.answered`-style flag set in the one-shot `ControlClient` only (five spots) while the persistent connection's `Reply { to: Call }` handler (call reply and initial-subscribe reply) forwarded the outcome unmarked made a host-replied `unavailable` read as "unreachable" through the follow-up classifier, so a second container could start beside a live server. Add `ControlError::answered(self) -> Self` (or one outcome decoder helper in `control/protocol.rs`) and call it wherever a `Reply` is decoded — one-shot client, persistent connection, both reply kinds — leaving the classifier one rule. The flag is client-local: `#[serde(skip)]` and default `false`, never on the wire (a JSON and a MessagePack round-trip omit it and decode `false`), and only an authenticated pinned-TLS `Reply` can set it. The doc must say `Reply { to: Call }` — host-side `Ask` replies have no consumer of the flag — and tests must pin wire absence plus both clients' classification (host Reply error → `answered == true` → `Answered`; dropped/closed connection → `false` → `Again`).

## Filesystem discipline

- Read/verify paths must check the PARENT dirs are plain: `Path::is_dir()` follows symlinks, so use
  `symlink_metadata(..).is_dir()` (or the shared `require_plain_dir`) in `identity::load`,
  `pairing::verify_and_consume`, `devices::load_doc`, `FileBackend::load` — a symlinked
  `control`/`tls` dir must fail closed without reading the external target. Write paths already
  refuse symlinked folders; reads must match.
- Modes: dirs 0700, files 0600 (`identity.json`, `pairing.json`, `devices.json`, and on a server with
  `--secret-store file` `secrets.json` and `key.pem`; with `keyring` both are in the store), cert 0644; atomic temp+rename; corrupt file errors without overwriting.

## Serve wiring

- Build the control tokio runtime BEFORE spawning the `control` thread (or signal startup failure
  back through a channel): a runtime/thread/bind failure must take the clean exit-1 path
  (`workspace::close_host`, exit 1, no path/secret in output) instead of leaving the host
  "running" with a health record for a listener that never serves.
- `declared_host_secrets` must share ONE live-host walk helper with `features/secrets`
  (`keys_set_in`) and have a test with a fixture manifest declaring a secret on a live host feature;
  `credential_key` derives from `backend_key` (one mapping, no second copy).
- `DEFAULT_SERVER_NAME` was dead once no caller used it: use it as the client default or remove it.
- Device token entropy: two UUIDv4 values give 244 random bits (32 bytes hex incl. 12 fixed
  version/variant bits), not 250/256 — fix the comment/spec wording or generate 32 direct CSPRNG
  bytes.
- `writer serve pair` must load the host settings and apply the device name through the SAME
  helper as `run_host` before `load_or_create` — otherwise `workspace.device-name` is ignored and
  the OS hostname is permanently stored in `identity.json` on a pair-first host.
- Pre-auth error contract: state the 5 s `Hello` timeout / bare-EOF exception in the spec
  sentence (send a `timeout` error `Reply` on timeout; EOF stays silent) — "any pre-auth failure
  sends one Reply" otherwise mismatches the code.
- `SecretBackend::delete` must have a production caller: `PluginSecrets::commit` should delete the
  document account when the committed state is empty instead of writing an empty document; a trait
  method with only test callers is flagged as dead.

## As-built names and pins (name these in a re-review brief)

- `Throttle`: `THROTTLE_MAX_FAILURES=5`, `THROTTLE_WINDOW=60 s`, `THROTTLE_MAX_PEERS=1024` (LRU-evict), keyed by peer `IpAddr`, checked at accept before TLS; one `refuse(stream, throttle, peer_ip, err)` helper records the failure then writes the error (`record_failure` before `send_error` on every failure arm); `devices::CAP_ERROR` = `too many paired devices`; `devices::has_device(data_dir, id)` is the bare existence check and `devices::device_matches(data_dir, device_id, token_hash)` (constant-time) under `DEVICES_LOCK` is the per-frame live-session re-check, with the session storing the `token_hash` returned by `authenticate` (revoke or revoke+re-pair with a fresh token both fail).
- `pairing::claim` (verify-not-consume) → `Claim::commit` / `Claim::restore`, `sweep_stale_claimed` (`CLAIMED_PREFIX`, older than `PAIRING_TTL_MS`, called from `issue` and `claim`); identity lock `control/.identity.lock` via `open_identity_lock` + `File::try_lock` (`load_or_create_with_limits(data_dir, wait, poll)`, `IDENTITY_LOCK_WAIT` 5 s / `IDENTITY_LOCK_POLL` 20 ms `pub(crate)`, lock file left in place after release — the first `create_new` + 30 s stale-reclaim shape was rejected as a TOCTOU and replaced by a kernel-released file lock; see the process-model bullet above).
- Dependencies as built: `rcgen = "=0.14.12"` (exact pin), `tokio-rustls = "0.26"` (0.26.6 already in the lock via reqwest), tokio feature `io-util`; the control runtime is a dedicated current-thread runtime (`enable_all`, disk work via `spawn_blocking`). Keep `<base>..HEAD -- Cargo.lock` to only those adds (revert cargo's `windows-sys`/`syn` churn) and `cargo metadata --locked` green.

## Tests and spec

- Tests that touch the process-global `device` state (`HOST_MODE`/`CONFIGURED`/`SHARING` — set by `configure_host_identity` / `serve/cli.rs`'s `pair_line`) must hold the one `device::lock_globals()` mutex AND restore the globals on every exit path (panic included): one RAII guard (`device::GlobalsGuard`, `#[cfg(test)] pub(crate)`: holds the mutex as a field, resets `host_mode=false` / `configured=""` / `sharing=true` in `new()` and in `Drop`, so the reset runs before the lock releases) reused by every caller — the three `serve` pair tests, `device.rs` tests, `device_tabs.rs`'s `Rig` and the control tests that read/generate identity. A pair test without the guard leaves `HOST_MODE = true` for the rest of the binary and another test's `set_configured("")` flips its `identity.name` to the OS hostname (a race that fails under `cargo test --lib -- device::tests serve::tests::serve_pair_*`); grep `set_host_mode(`/`set_configured(`/`set_sharing(` in tests for unguarded siblings before committing.
- Bind ephemeral ports: `--listen 127.0.0.1:0` and read the bound `addr` from the health record; for
  a negative health probe reserve a free port (`TcpListener::bind("127.0.0.1:0")`, read
  `local_addr()`, drop) — never hard-code `18443`/`18444`/`8443`.
- Keep the as-built spec sentence (§4.1 pre-auth refusals) aligned with the code at the same time
  the code changes, not in a follow-up.
- `host.info.features` from the registry needs a test with a LIVE host feature: a `TestHost`
  whose `feature_live` always returns false (or a real host with `Features` unset) makes every
  `features == []` assertion vacuous.
- The spec §8 control-vector fixture (`shared/control-vectors.json`, incl. the `Call` id 1 vs
  `Ask` id 1 discriminator collision): add it with a codec test or record the deferral in the
  spec's as-built notes.
