// @vitest-environment jsdom
// The retry line (issue #9): a backend that retries by itself shows one small countdown line where
// "Working" is, never an error card; the next event of the turn clears it; when the retries run
// out the turn's own error is the one card. One event, one view, for every backend.
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";
import { TurnFooter } from "@features/agent/web/components/turn-footer";
import { appendUserTurn, createChat, reduceEvent } from "@features/agent/web/lib/reduce";
import { retryText } from "@features/agent/web/lib/timeline";
import type { Chat } from "@features/agent/web/lib/transcript";
import type { AgentEvent } from "@features/agent/web/lib/events";

const retrying = (over: Partial<Extract<AgentEvent, { type: "retrying" }>> = {}): AgentEvent => ({
  type: "retrying",
  attempt: 2,
  maxAttempts: 5,
  delayMs: 12_000,
  cause: "rate-limit",
  ...over,
});

const running = (): Chat =>
  appendUserTurn(createChat("c1"), { messageId: "u1", text: "hi", context: [] }, 0, true);

describe("retry status in the reducer", () => {
  it("is a status, not an error: the chat stays busy and no error is set", () => {
    const chat = reduceEvent(running(), retrying(), 1000);
    expect(chat.retry).toEqual({ attempt: 2, maxAttempts: 5, at: 13_000, cause: "rate-limit" });
    expect(chat.error).toBeNull();
    expect(chat.state).toBe("running");
    // a start that is retrying stays starting, never idle
    const starting = appendUserTurn(
      createChat("c2"),
      { messageId: "u", text: "x", context: [] },
      0,
      false,
    );
    expect(reduceEvent(starting, retrying(), 1000).state).toBe("starting");
  });

  it("is cleared by the next event of the turn, and kept by another retry", () => {
    let chat = reduceEvent(running(), retrying(), 1000);
    chat = reduceEvent(chat, retrying({ attempt: 3 }), 2000);
    expect(chat.retry?.attempt).toBe(3);
    chat = reduceEvent(
      chat,
      { type: "text", messageId: "m", blockIndex: 0, phase: "delta", text: "hello" } as never,
      3000,
    );
    expect(chat.retry).toBeNull();
  });

  it("gives one error card when the retries run out", () => {
    let chat = reduceEvent(running(), retrying(), 1000);
    chat = reduceEvent(
      chat,
      { type: "error", kind: "rate-limit", message: "gave up", retryable: false },
      2000,
    );
    expect(chat.retry).toBeNull();
    expect(chat.error).toMatchObject({ message: "gave up" });
    expect(chat.state).toBe("error");
  });

  it("is a transient field of the chat: nothing of it is a turn or a block", () => {
    const chat = reduceEvent(running(), retrying(), 1000);
    expect(JSON.stringify(chat.turns)).not.toContain("rate-limit");
  });
});

describe("retry text", () => {
  const base = { attempt: 2, maxAttempts: 5, cause: "rate-limit" as const };
  it("counts down, then reads now, and degrades without a time or a maximum", () => {
    expect(retryText({ ...base, at: 13_000 }, 1000)).toBe(
      "Retrying in 12s (attempt 2 of 5) · rate limit",
    );
    expect(retryText({ ...base, at: 13_000 }, 13_000)).toBe(
      "Retrying now (attempt 2 of 5) · rate limit",
    );
    expect(retryText({ ...base, at: null, maxAttempts: null, cause: "network" }, 0)).toBe(
      "Retrying (attempt 2) · network",
    );
  });
});

describe("the retry line in the footer", () => {
  let host: HTMLDivElement;
  let root: Root;
  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    vi.useFakeTimers();
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });
  afterEach(() => {
    act(() => root.unmount());
    host.remove();
    vi.useRealTimers();
  });

  it("ticks each second where Working was, and Working is back once it clears", () => {
    const now = Date.now();
    let chat = reduceEvent(running(), retrying({ delayMs: 3000 }), now);
    const turn = () => chat.turns[chat.turns.length - 1]!;
    act(() => root.render(<TurnFooter turn={turn()} retry={chat.retry} />));
    const line = () => host.querySelector("[data-agent-retry]")?.textContent;
    expect(line()).toBe("Retrying in 3s (attempt 2 of 5) · rate limit");
    act(() => void vi.advanceTimersByTime(1000));
    expect(line()).toBe("Retrying in 2s (attempt 2 of 5) · rate limit");
    act(() => void vi.advanceTimersByTime(3000));
    expect(line()).toBe("Retrying now (attempt 2 of 5) · rate limit");
    expect(host.querySelector("[data-agent-card], [data-agent-error]")).toBeNull();
    chat = { ...chat, retry: null };
    act(() => root.render(<TurnFooter turn={turn()} retry={chat.retry} />));
    expect(host.querySelector("[data-agent-retry]")).toBeNull();
    expect(host.textContent).toContain("Working");
  });
});
