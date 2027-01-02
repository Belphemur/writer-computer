import { Image01Icon } from "@hugeicons/core-free-icons";
import { convertFileSrc } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { useChatFollowed } from "@features/agent/web/hooks/use-agent";
import type { ChatId } from "@features/agent/web/lib/events";
import {
  keptPicture,
  ownersPicture,
  type OwnersPicture,
} from "@features/agent/web/stores/remote-pictures";
import { Ico } from "./agent-icon";

/** The asset-protocol URL of a vault-relative image, or null without a vault or a webview. */
function srcOf(root: string | null, path: string): string | null {
  if (!root || path.startsWith("/") || path.split("/").includes("..")) return null;
  try {
    return convertFileSrc(`${root.replace(/\/$/, "")}/${path}`);
  } catch {
    return null; // no Tauri runtime (tests, the playground)
  }
}

/** The picture of a followed chat's message as its owner has it: the file at the same path here can be
 *  another one. `waiting`: the owner is being asked, so nobody knows yet whether the one here is it. */
function useOwnersPicture(chatId: ChatId | undefined, path: string) {
  const followed = useChatFollowed(chatId);
  const [picture, setPicture] = useState<OwnersPicture | undefined>(() =>
    chatId ? keptPicture(chatId, path) : undefined,
  );
  const [failed, setFailed] = useState(false);
  const ask = followed && !picture;
  useEffect(() => {
    if (!ask || !chatId) return;
    let shown = true;
    void ownersPicture(chatId, path).then((answer) => {
      if (!shown) return;
      if (answer) setPicture(answer);
      else setFailed(true);
    });
    return () => {
      shown = false;
    };
  }, [ask, chatId, path]);
  return { url: picture?.url ?? null, waiting: ask && !failed };
}

/** A small thumbnail of a chat image (composer chip, transcript). A file that cannot be shown
 *  (moved, outside the asset scope) falls back to an icon; the name stays readable elsewhere.
 *  `chatId`: the chat whose message has it. */
export function ChatImageThumb({
  path,
  className,
  chatId,
}: {
  path: string;
  className?: string;
  chatId?: ChatId;
}) {
  const root = useWorkspaceRoot();
  const owners = useOwnersPicture(chatId, path);
  const [broken, setBroken] = useState<string | null>(null);
  const src = owners.waiting ? null : (owners.url ?? srcOf(root, path));
  if (!src || src === broken)
    return (
      <span
        data-agent-image-fallback
        className={`inline-flex items-center justify-center text-text-muted ${className ?? ""}`}
      >
        <Ico icon={Image01Icon} size={14} />
      </span>
    );
  return (
    <img
      src={src}
      alt=""
      draggable={false}
      data-agent-image-thumb
      onError={() => setBroken(src)}
      className={`object-cover ${className ?? ""}`}
    />
  );
}
