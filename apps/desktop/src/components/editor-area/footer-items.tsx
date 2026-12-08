import type { ReactNode } from "react";
import type { DocumentStats } from "@/lib/document-stats";
import { NoteZoomItem } from "./note-zoom-item";

function FooterMetric({ label, value }: { label: string; value: number }) {
  return (
    <div className="flex items-center gap-1.5">
      <span className="text-[var(--text-muted)]">{value.toLocaleString()}</span>
      <span>{label}</span>
    </div>
  );
}

const count = <K extends string>(
  settingKey: K,
  menuLabel: string,
  footerLabel: string,
  statKey: keyof DocumentStats,
) => ({
  settingKey,
  menuLabel,
  render: (stats: DocumentStats): ReactNode => (
    <FooterMetric label={footerLabel} value={stats[statKey]} />
  ),
});

/**
 * Registry of the core footer items, in order: the setting key that toggles each one, its label in
 * the context menu, and what it renders (the counts, then the note zoom). The footer and its
 * context menu both iterate this list: add an item here and both stay in sync.
 */
export const FOOTER_ITEMS = [
  count("statusbar.show-words", "Words", "words", "words"),
  count("statusbar.show-characters", "Characters", "characters", "characters"),
  count("statusbar.show-paragraphs", "Paragraphs", "paragraphs", "paragraphs"),
  {
    settingKey: "statusbar.show-zoom",
    menuLabel: "Zoom",
    render: (): ReactNode => <NoteZoomItem />,
  },
] as const;

export type FooterItemSettingKey = (typeof FOOTER_ITEMS)[number]["settingKey"];
