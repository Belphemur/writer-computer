import { branchAgentChat, setAgentChatBackend } from "@features/agent/web/hooks/agent-api";
import { Spinner } from "@/components/spinner";
import { useBranching, useChatBackendLock } from "@features/agent/web/hooks/use-agent";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import type { ChatId } from "@features/agent/web/lib/events";
import { useUsableBackends } from "@features/agent/web/stores/backend-usability";
import { ChipMenu, ChipMenuItem, ChipMenuRadio } from "./chip-menu";

/**
 * The harness chip next to the model chip: which agent the chat talks to. Drawn only while two or
 * more backends are usable (feature on, program found), so a Claude-only window has none. Before
 * the first message the menu switches the chat's backend; after it the chat keeps its backend (the
 * chip names it, locked) and the menu branches it onto another one (its agent writes a summary, the
 * new chat starts from it). Names are the descriptor's.
 */
export function BackendChip({ chatId }: { chatId: ChatId }) {
  const { exists, backendId, locked } = useChatBackendLock(chatId);
  const usable = useUsableBackends();
  const branching = useBranching();
  const summarizing = branching?.chatId === chatId;
  if (!exists || usable.length < 2) return null;
  const current = backendOrDefault(backendId);
  return (
    <ChipMenu
      menuLabel="Harness"
      width={192}
      buttonProps={{
        "aria-label": `Harness: ${current.label}${locked ? " (locked)" : ""}`,
        "data-agent-backend-chip": true,
        "data-locked": locked || undefined,
        children: (
          <>
            {summarizing && <Spinner size={11} />}
            {`${current.label} ▾`}
          </>
        ),
      }}
    >
      {(close) =>
        usable.map((b) => {
          const here = b.id === current.id;
          if (!locked || here) {
            return (
              <ChipMenuRadio
                key={b.id}
                checked={here}
                data-agent-backend-option={b.id}
                disabled={locked}
                className="disabled:opacity-100"
                onSelect={() => {
                  close();
                  setAgentChatBackend(chatId, b.id);
                }}
              >
                {b.label}
              </ChipMenuRadio>
            );
          }
          return (
            <ChipMenuItem
              key={b.id}
              data-agent-backend-branch={b.id}
              disabled={branching !== null}
              onSelect={() => {
                close();
                void branchAgentChat(chatId, { backendId: b.id });
              }}
            >
              Branch to {b.product}
            </ChipMenuItem>
          );
        })
      }
    </ChipMenu>
  );
}
