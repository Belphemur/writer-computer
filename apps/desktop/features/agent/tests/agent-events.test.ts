import { describe, expect, it } from "vite-plus/test";
import {
  AGENT_EVENT_TYPES,
  isAgentEvent,
  type AgentEvent,
  type AgentEventEnvelope,
} from "@features/agent/web/lib/events";

// Written by the Rust mapper (`WRITER_UPDATE_GOLDEN=1 cargo test golden`) from anonymised real
// claude 2.1.325 captures; this test reads the same files so the two sides cannot drift.
const golden = import.meta.glob("@shared/agent-golden/*.events.json", {
  eager: true,
  import: "default",
}) as Record<string, unknown[]>;

function* walkKeys(value: unknown): Generator<string> {
  if (Array.isArray(value)) {
    for (const v of value) yield* walkKeys(v);
  } else if (typeof value === "object" && value !== null) {
    for (const [k, v] of Object.entries(value)) {
      yield k;
      yield* walkKeys(v);
    }
  }
}

describe("agent event contract", () => {
  it("has golden streams from the Rust mapper", () => {
    expect(Object.keys(golden).length).toBeGreaterThanOrEqual(6);
  });

  it("every golden event is a known kebab-case type with camelCase fields", () => {
    for (const [file, events] of Object.entries(golden)) {
      expect(events.length, file).toBeGreaterThan(0);
      for (const ev of events) {
        expect(isAgentEvent(ev), `${file}: ${JSON.stringify(ev).slice(0, 120)}`).toBe(true);
      }
      // tool inputs are free-form JSON from the CLI (file_path, ...): only check envelope keys
      for (const ev of events as AgentEvent[]) {
        const { input: _input, suggestions: _suggestions, ...rest } = ev as Record<string, unknown>;
        for (const key of walkKeys(rest)) expect(key, `${file}: ${key}`).not.toContain("_");
      }
    }
  });

  it("covers most event types across the golden files", () => {
    const seen = new Set<string>();
    for (const events of Object.values(golden))
      for (const e of events as AgentEvent[]) seen.add(e.type);
    // session-ended, error and model-refused are produced by the runner, not by the mapper
    const runnerOnly = new Set([
      "session-ended",
      "error",
      "permission-resolved",
      "question-resolved", // the runner resolves a question the user answered (the CLI's withdrawal is the mapper's)
      "model-refused",
      "turn-changes",
      "session-changes", // the runner reads the files
      "session-reloaded",
      "steer-undelivered", // the runner's watchdog
      "message-received", // the runner turns the CLI's echo of a queued line into this
      "subagent-started", // the runner resolves the role and the model
      "notice", // the transport's word on a start (no golden: no capture shows one)
      "secret-request", // the runner opens it for a request that came over the socket
      "secret-row-stored", // the runner marks one row of a request card stored
      "secret-run-request", // the runner opens it when an online run asks for secrets
      "secret-resolved", // the runner closes it when the card is answered
      "chat-secret-allowances", // the runner lists the chat's "Allow for this chat" (D7)
      "runs-in-flight", // the session counts the runs of the chat that are in flight
      "secret-run-covered", // the runner notes a run an allowance covered (D7)
      "card-waiting", // the runner says a running call waits on a card (D8)
      "card-answered", // the runner says how and where a card was answered
      "retrying", // a retry is not in the goldens (synthetic mapper tests cover it)
    ]);
    for (const t of AGENT_EVENT_TYPES) {
      if (!runnerOnly.has(t)) expect(seen.has(t), t).toBe(true);
    }
    expect(seen.has("permission-resolved")).toBe(true); // from control_cancel_request
  });

  it("narrows on the discriminant (compile-time exhaustiveness)", () => {
    const describeEvent = (e: AgentEvent): string => {
      switch (e.type) {
        case "session-started":
          return e.sessionId;
        case "text-delta":
        case "text":
          return e.text;
        case "thinking":
          return e.phase;
        case "tool-call-started":
          return e.tool;
        case "tool-call-input-delta":
          return e.partialJson;
        case "tool-call-input":
          return String(e.toolCallId);
        case "tool-call-finished":
          return e.outcome;
        case "permission-request":
          return e.requestId;
        case "permission-resolved":
          return e.resolution;
        case "question-request":
          return e.requestId;
        case "question-resolved":
          return e.resolution;
        case "usage":
          return e.scope;
        case "model-refused":
          return e.requested ?? "";
        case "rate-limit":
          return e.status;
        case "turn-finished":
          return e.reason;
        case "error":
          return e.kind;
        case "turn-changes":
          return e.turnId;
        case "session-changes":
          return String(e.files.length);
        case "session-ended":
          return e.reason;
        case "session-reloaded":
          return e.reason ?? "";
        case "notice":
          return e.text;
        case "retrying":
          return e.cause;
        case "steer-undelivered":
        case "message-received":
          return e.messageId;
        case "subagent-message":
          return e.parentToolCallId;
        case "subagent-started":
          return e.name;
        case "subagent-model":
          return e.model;
        case "subagent-status":
          return e.status;
        case "secret-request":
          return e.secrets.map((r) => r.name).join(",");
        case "secret-row-stored":
          return e.name;
        case "secret-run-request":
          return e.secrets.join(",");
        case "secret-resolved":
          return e.outcome;
        case "chat-secret-allowances":
          return e.allowances.map((a) => a.id).join(",");
        case "runs-in-flight":
          return String(e.count);
        case "secret-run-covered":
          return e.secrets.join(",");
        case "card-waiting":
        case "card-answered":
          return e.cardId;
        default: {
          const never: never = e;
          return never;
        }
      }
    };
    for (const events of Object.values(golden)) {
      for (const e of events as AgentEvent[]) expect(typeof describeEvent(e)).toBe("string");
    }
  });

  it("builds envelopes with the documented shape", () => {
    const env: AgentEventEnvelope = {
      chatId: "c",
      seq: 1,
      event: { type: "text", messageId: "m", blockIndex: 0, text: "x" },
    };
    expect(JSON.parse(JSON.stringify(env))).toEqual(env);
  });

  it("rejects non-events", () => {
    expect(isAgentEvent(null)).toBe(false);
    expect(isAgentEvent({ type: "nope" })).toBe(false);
    expect(isAgentEvent("text")).toBe(false);
  });
});
