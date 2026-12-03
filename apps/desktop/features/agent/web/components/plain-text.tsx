import { splitUrls } from "@/lib/plain-urls";

/**
 * Words the agent wrote, as plain text: no links, no markdown, nothing clickable. A URL stays in
 * the text and its domain is in bold, so the reader checks the address before pasting anything
 * (`splitUrls`); an address read two ways says so. Line breaks are kept.
 */
export function PlainText({ text }: { text: string }) {
  return (
    <span className="whitespace-pre-line break-words">
      {splitUrls(text).map((p, i) =>
        p.kind === "domain" ? (
          <strong key={i} data-plain-domain className="font-semibold text-text-primary">
            {p.text}
          </strong>
        ) : p.kind === "warning" ? (
          <strong key={i} data-plain-warning className="font-semibold text-[var(--agent-warn)]">
            {p.text}
          </strong>
        ) : (
          <span key={i}>{p.text}</span>
        ),
      )}
    </span>
  );
}
