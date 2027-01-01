import { describe, expect, it } from "vite-plus/test";
import type { ContextRef } from "@features/agent/web/lib/events";
import {
  fitsBehind,
  heldChip,
  messagesOf,
  nextLine,
  withMore,
  writtenChip,
  type PendingText,
} from "@features/agent/web/lib/queued-message";

const image = (path: string): ContextRef => ({ kind: "image", path });
const words = (text: string): PendingText => ({ text, context: [] });
const picture = (text: string): PendingText => ({ text, context: [image(`${text}.png`)] });
const texts = (messages: readonly PendingText[]) => messages.map((m) => m.text);

describe("what waits behind a running turn", () => {
  it("words join, with each other and with one message of files", () => {
    const chip = heldChip([words("a"), picture("b"), words("c")])!;
    expect(chip).toMatchObject({ text: "a\n\nb\n\nc", id: null, context: [image("b.png")] });
    expect(chip.tail).toBeUndefined();
    expect(texts(messagesOf(chip))).toEqual(["a\n\nb\n\nc"]);
    expect(heldChip([])).toBeUndefined();
  });

  it("two messages of files stay two, in order, and the chip shows both", () => {
    const chip = heldChip([picture("a"), words("b"), picture("c"), words("d")])!;
    expect(chip.text).toBe("a\n\nb\n\nc\n\nd");
    expect(chip.context).toEqual([image("a.png"), image("c.png")]);
    expect(texts(messagesOf(chip))).toEqual(["a\n\nb", "c\n\nd"]);
    expect(texts(messagesOf(withMore(chip, picture("e"))))).toEqual(["a\n\nb", "c\n\nd", "e"]);
  });

  it("behind a written line, only what fits is written again with it", () => {
    const line = picture("a");
    const chip = withMore(withMore(writtenChip("m1", line), words("b")), picture("c"));
    expect(chip).toMatchObject({ id: "m1", text: "a\n\nb\n\nc" });
    expect(fitsBehind(line, chip.tail!)).toBe(false);
    expect(fitsBehind(line, [words("b")])).toBe(true);
    expect(fitsBehind(line, [])).toBe(false);

    const back = nextLine(line, [words("b"), picture("c")], true)!;
    expect([back.line.text, texts(back.tail)]).toEqual(["a\n\nb", ["c"]]);
    const kept = nextLine(line, [words("b"), picture("c")], false)!;
    expect([kept.line.text, texts(kept.tail)]).toEqual(["b", ["c"]]);
    expect(nextLine(line, [], false)).toBeNull();
  });

  it("a joined message is accepted when the files in it were", () => {
    const accepted = { ...picture("a"), accepted: true };
    expect(heldChip([accepted, words("b")])!.accepted).toBe(true);
    expect(heldChip([words("b"), picture("a")])!.accepted).toBeUndefined();
  });
});
