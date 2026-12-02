import { detectAgentBinary } from "@features/agent/web/hooks/agent-api";
import { useAgentBackend, useAgentBinary, useAgentChat } from "@features/agent/web/hooks/use-agent";
import { backendOrDefault } from "@features/agent/web/lib/backends";
import type { ChatId } from "@features/agent/web/lib/events";
import { openExternal } from "@/lib/link-activation";
import { SparklesIcon } from "@hugeicons/core-free-icons";
import { retargetChatProject } from "@features/agent/web/lib/project-actions";
import { Ico } from "./agent-icon";
import { BranchedFromHeader } from "./branch-links";
import { Button, chooseBinary } from "./error-card";
import { ProjectSwitcher } from "./project-switcher";

export function BinaryMissingCard({ backendId }: { backendId: string }) {
  const backend = backendOrDefault(backendId);
  return (
    <div
      role="alert"
      data-agent-binary-missing
      className="rounded-xl border border-[var(--agent-warn)] bg-[var(--surface-card)] p-3 text-[13px]"
    >
      <p className="font-medium">{backend.product} was not found</p>
      <p className="mt-1 text-text-secondary">
        Writer looks for the <code>{backend.program}</code> program on your PATH, your login shell
        PATH and the usual install folders. Install {backend.product} or choose where it is.
      </p>
      <div className="mt-2 flex flex-wrap gap-1.5">
        <Button onClick={() => void chooseBinary(backend.id)}>Choose binary…</Button>
        {backend.installUrl && (
          <Button onClick={() => void openExternal(backend.installUrl!)}>
            Install {backend.product}
          </Button>
        )}
        <Button onClick={() => void detectAgentBinary(backend.id)}>Check again</Button>
      </div>
    </div>
  );
}

/** The heading of a chat with no message yet (spec "New chat page"): where the chat starts, with
 *  the project switcher as a chip. The pane puts the composer right under it and the recent chats
 *  below (`NewChatRecent`); the whole page is the one scroller. */
export function EmptyState({ chatId }: { chatId: ChatId }) {
  const chat = useAgentChat(chatId);
  const backend = backendOrDefault(chat?.backendId);
  const binary = useAgentBinary(backend.id);
  const transport = useAgentBackend();
  return (
    <div data-agent-empty className="flex flex-1 flex-col justify-end gap-3 px-5 pt-6 pb-2">
      <BranchedFromHeader chatId={chatId} className="" />
      <div className="flex items-center gap-2">
        <Ico icon={SparklesIcon} size={22} className="text-[var(--accent)]" />
        <h2 className="text-[22px] font-medium text-text-primary">Welcome</h2>
      </div>
      <div className="flex flex-wrap items-center gap-x-1.5 text-[13px] text-text-secondary">
        <span>You&apos;re starting a chat in</span>
        <ProjectSwitcher
          projectPath={chat?.projectPath ?? null}
          onChoose={(path) => retargetChatProject(chatId, path)}
        />
      </div>
      {binary?.found === false && <BinaryMissingCard backendId={backend.id} />}
      {transport === "mock" && (
        <p data-agent-demo className="text-[12px] text-text-muted">
          Demo backend: replies are recorded sessions. Try the words <em>write</em> (permission),{" "}
          <em>deny</em>, <em>stop</em>, <em>read</em> (tools) or <em>again</em> (two turns).
        </p>
      )}
    </div>
  );
}
