/**
 * Puts a message's rendered blocks into `host`, keeping the nodes of the leading blocks whose HTML
 * is the same string as at the last call and replacing every node from the first block that
 * differs. While text streams, the blocks before the last are normally unchanged, so a table or a
 * code block above the tail keeps its node (and what is attached to it: a copy button, a
 * selection inside it); the tail's nodes are rebuilt at each change. If an earlier block changes
 * (the Markdown pass re-read it differently), it and everything after it are rebuilt. `parts` is
 * sanitised HTML (`renderAgentMarkdownBlocks`); a `template` parses it as `innerHTML` would,
 * without running anything.
 */
const shown = new WeakMap<Element, { parts: readonly string[]; nodes: Node[][] }>();

export function syncBlocks(host: Element, parts: readonly string[]): void {
  const prev = shown.get(host) ?? { parts: [], nodes: [] };
  let keep = 0;
  while (keep < parts.length && keep < prev.parts.length && parts[keep] === prev.parts[keep])
    keep++;
  if (keep === parts.length && keep === prev.parts.length) return;
  for (let i = keep; i < prev.nodes.length; i++)
    for (const n of prev.nodes[i]!) n.parentNode?.removeChild(n);
  const nodes = prev.nodes.slice(0, keep);
  const template = document.createElement("template");
  for (let i = keep; i < parts.length; i++) {
    template.innerHTML = parts[i]!;
    const created = [...template.content.childNodes];
    host.append(...created);
    nodes.push(created);
  }
  shown.set(host, { parts, nodes });
}
