// `splitUrls`: the plain-text rendering of words from an untrusted source (ADR 2026-12-02,
// addendum 3, point 3). The domain of a URL is the real host, picked out for bold, never a link.
import { describe, expect, it } from "vite-plus/test";
import { splitUrls } from "../src/lib/plain-urls";

const domains = (text: string) =>
  splitUrls(text)
    .filter((p) => p.kind === "domain")
    .map((p) => p.text);
const joined = (text: string) =>
  splitUrls(text)
    .filter((p) => p.kind !== "warning")
    .map((p) => p.text)
    .join("");
const warned = (text: string) => splitUrls(text).some((p) => p.kind === "warning");

describe("splitUrls", () => {
  it("leaves text without a URL alone", () => {
    expect(splitUrls("Atlassian > Account settings")).toEqual([
      { kind: "text", text: "Atlassian > Account settings" },
    ]);
    expect(splitUrls("")).toEqual([]);
  });

  it("picks out the domain of each URL and keeps every character of the text", () => {
    const text =
      "Go to https://id.atlassian.com/manage/api-tokens, then http://localhost:3000/x and www.example.org.";
    expect(domains(text)).toEqual(["id.atlassian.com", "localhost", "www.example.org"]);
    expect(joined(text)).toBe(text);
  });

  it("treats the end of a sentence as text, not as part of the address", () => {
    expect(splitUrls("see (https://a.test/p).")).toEqual([
      { kind: "text", text: "see (" },
      { kind: "text", text: "https://" },
      { kind: "domain", text: "a.test" },
      { kind: "text", text: "/p)." },
    ]);
  });

  it("bolds the real host, not the user-info before an @ that makes a link look like another site", () => {
    const text = "https://atlassian.net@evil.example/login";
    expect(domains(text)).toEqual(["evil.example"]);
    expect(joined(text)).toBe(text);
  });

  it("shows an international name in its ASCII form, so a look-alike letter cannot pass", () => {
    // a Cyrillic "а" in place of the Latin one
    expect(domains("https://аpple.com/login")).toEqual(["xn--pple-43d.com"]);
  });

  it("lower-cases the domain and reads a markdown link as plain text with its address", () => {
    const text = "[click](https://EVIL.Example.com/a)";
    expect(domains(text)).toEqual(["evil.example.com"]);
    expect(joined(text)).toContain("[click](https://");
  });

  it("bolds the host the parser reads when a backslash makes the text look like another site", () => {
    // the parser reads `\` as `/`: this goes to evil.com, whatever follows the `@`
    const text = "https://evil.com\\@id.atlassian.com/manage";
    expect(domains(text)).toEqual(["evil.com"]);
    expect(joined(text)).toBe(text);
    expect(warned(text)).toBe(true);
  });

  it("says where a URL goes when the parser's host is not in the text as written", () => {
    // a fullwidth "e": the parser maps it to Latin, so "evil.com" is nowhere in the text
    const text = "https://\uff45vil.com\\@good.com/x";
    expect(domains(text)).toEqual(["evil.com"]);
    // the whole rendering: the URL as written, then "(goes to <host>)" with the host picked out;
    // the "(unusual address)" warning is for a host that IS in the text, so it is not here
    expect(splitUrls(text)).toEqual([
      { kind: "text", text },
      { kind: "warning", text: " (goes to " },
      { kind: "domain", text: "evil.com" },
      { kind: "warning", text: ")" },
    ]);
    expect(splitUrls(text).some((p) => p.text.includes("unusual"))).toBe(false);
    // a bare address with a backslash is read the same way
    expect(domains("open evil.com\\@good.com/x now")).toEqual(["evil.com"]);
    expect(warned("open evil.com\\@good.com/x now")).toBe(true);
    // the whole rendering of the bare one: the host is in the text, so it is bolded in place
    expect(splitUrls("open evil.com\\@good.com/x now")).toEqual([
      { kind: "text", text: "open " },
      { kind: "domain", text: "evil.com" },
      { kind: "text", text: "\\@good.com/x" },
      { kind: "warning", text: " (unusual address)" },
      { kind: "text", text: " now" },
    ]);
  });

  it("bolds the real host after an encoded @ in the user-info", () => {
    const text = "https://good.com%40x@evil.com/a";
    expect(domains(text)).toEqual(["evil.com"]);
    expect(joined(text)).toBe(text);
    expect(warned(text)).toBe(false);
  });

  it("bolds a bare host.tld/path address, with every label of the host", () => {
    const text = "open id.atlassian.com.evil.io/x to sign in";
    expect(domains(text)).toEqual(["id.atlassian.com.evil.io"]);
    expect(joined(text)).toBe(text);
    expect(domains("see https://a.test/p and b.example.org:8080/q")).toEqual([
      "a.test",
      "b.example.org",
    ]);
  });

  it("leaves file names, paths and abbreviations that are not addresses alone", () => {
    for (const text of [
      "edit src/lib/foo.ts and notes.md",
      "e.g. the file README.md/ is not a host",
      "version 1.2.3 of docs/api.v2/spec",
      "me@example.com wrote it",
    ]) {
      expect(domains(text), text).toEqual([]);
    }
  });

  it("an address the parser cannot read is shown as written with a warning and no bold", () => {
    const text = "see https://exa mple.com/x or http://[::1/x";
    expect(joined(text)).toBe(text);
    expect(warned("go to http://[::1/x now")).toBe(true);
    expect(domains("go to http://[::1/x now")).toEqual([]);
  });
});
