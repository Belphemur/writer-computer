import { useOpenCommandPalette } from "@/hooks/use-command-palette";
import { DeviceTabsList } from "./device-tabs-list";
import "@/lib/keybindings/core-bindings";
import { keybindings } from "@/lib/keybindings/registry";

function Shortcut({ children }: { children: string }) {
  return (
    <kbd className="text-[11px] tracking-[0.2em] text-[var(--text-icon-muted)]">{children}</kbd>
  );
}

export function NewTabPage() {
  const openCommandPalette = useOpenCommandPalette();

  return (
    <div className="flex h-full flex-col overflow-y-auto px-6 py-10">
      <div className="my-auto flex flex-col items-center">
        <div className="flex flex-col items-center gap-3">
          <button
            type="button"
            onClick={() => openCommandPalette("create-file")}
            className="flex items-center gap-1.5 text-[13px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
          >
            Create new note
            <Shortcut>{keybindings.shortcutFor("new-file") ?? ""}</Shortcut>
          </button>

          <button
            type="button"
            onClick={() => openCommandPalette("search")}
            className="flex items-center gap-1.5 text-[13px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
          >
            Search
            <Shortcut>{keybindings.shortcutFor("go-to-file") ?? ""}</Shortcut>
          </button>
        </div>
        <DeviceTabsList />
      </div>
    </div>
  );
}
