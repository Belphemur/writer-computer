// Text from somewhere untrusted (an agent's reason for asking for a secret, which may come from a
// page it read) shown as plain text with nothing clickable: a URL stays in the text, and its
// domain, the part a reader must check, is picked out in bold (ADR 2026-12-02, addendum 3,
// point 3). The domain is the host the URL parser reads (`new URL(...).hostname`, the one a
// browser would go to): the user-info before an `@` is not it, a backslash is a slash to the
// parser, and an international name shows as its ASCII (punycode) form, so a look-alike letter
// cannot pass. Where the hand split of the text and the parser disagree on the host, the URL is
// shown as written with a warning after it, and "(goes to <host>)" when the parser's host is not
// in the text as written.

export type Piece =
  | { kind: "text"; text: string }
  | { kind: "domain"; text: string }
  /** Said after a URL whose host could not be read the same two ways. */
  | { kind: "warning"; text: string };

const SCHEME_URL = "(?:https?:\\/\\/|www\\.)[^\\s<>\"'`]+";
/** A bare `host.tld/path` (a path is what makes it an address and not a file name or a word; the
 *  parser reads a backslash as a slash, so it counts too). */
const BARE_URL =
  "(?<![\\w@./:-])(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\\.)+[a-z]{2,24}(?::\\d+)?[/\\\\][^\\s<>\"'`]+";
const URL_RE = new RegExp(`${SCHEME_URL}|${BARE_URL}`, "gi");
/** What ends a sentence, not an address. */
const TRAILING = /[.,;:!?)\]}>]+$/;

export const UNUSUAL_ADDRESS = " (unusual address)";

function asciiHost(host: string): string {
  try {
    return new URL(`https://${host}`).hostname;
  } catch {
    return host;
  }
}

/** The host the URL parser reads in `raw` (a scheme-less one is read as https), or null. */
function parsedHost(raw: string): string | null {
  try {
    return new URL(/^https?:\/\//i.test(raw) ? raw : `https://${raw}`).hostname.toLowerCase();
  } catch {
    return null;
  }
}

/** `text` as pieces: plain text, the domain of every URL in it, and a warning after a URL whose
 *  host the hand split and the parser read differently. */
export function splitUrls(text: string): Piece[] {
  const out: Piece[] = [];
  let at = 0;
  const push = (kind: Piece["kind"], t: string) => {
    if (t) out.push({ kind, text: t } as Piece);
  };
  for (const m of text.matchAll(URL_RE)) {
    const start = m.index;
    let raw = m[0];
    const trail = TRAILING.exec(raw)?.[0] ?? "";
    raw = raw.slice(0, raw.length - trail.length);
    const parts = /^(https?:\/\/)?([^/?#]*)(.*)$/is.exec(raw);
    if (!parts) continue;
    const [, scheme = "", authority = "", rest = ""] = parts;
    const atSign = authority.lastIndexOf("@");
    const userinfo = authority.slice(0, atSign + 1);
    const hostPort = authority.slice(atSign + 1);
    const port = /:\d*$/.exec(hostPort)?.[0] ?? "";
    const host = hostPort.slice(0, hostPort.length - port.length);
    push("text", text.slice(at, start));
    at = start + m[0].length;
    const real = parsedHost(raw);
    const hand = host ? asciiHost(host).toLowerCase() : null;
    if (real !== null && real === hand) {
      push("text", scheme + userinfo);
      push("domain", real);
      push("text", port + rest + trail);
      continue;
    }
    // the two readings differ (a backslash, an encoded character...): show what the parser reads
    // where it can be found in the text; where it cannot (a look-alike letter the parser maps to
    // another), the URL as written and "(goes to <host>)" after it
    const found = real === null ? -1 : raw.toLowerCase().indexOf(real);
    if (real !== null && found >= 0) {
      push("text", raw.slice(0, found));
      push("domain", real);
      push("text", raw.slice(found + real.length));
      push("warning", UNUSUAL_ADDRESS);
    } else if (real !== null) {
      push("text", raw);
      push("warning", " (goes to ");
      push("domain", real);
      push("warning", ")");
    } else {
      push("text", raw);
      push("warning", UNUSUAL_ADDRESS);
    }
    push("text", trail);
  }
  push("text", text.slice(at));
  return out;
}
