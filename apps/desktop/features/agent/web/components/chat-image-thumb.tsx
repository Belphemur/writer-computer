import { Image01Icon } from "@hugeicons/core-free-icons";
import { convertFileSrc } from "@tauri-apps/api/core";
import { useState } from "react";
import { useWorkspaceRoot } from "@/hooks/use-workspace";
import { useChatFollowed } from "@features/agent/web/hooks/use-agent";
import type { ChatId } from "@features/agent/web/lib/events";
import { remotePicture } from "@features/agent/web/stores/remote-chat";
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

type Props = {
  path: string;
  className?: string;
  /** The chat whose message has it: while that chat is followed, its owner is asked for a picture
   *  this vault has not (yet). */
  chatId?: ChatId;
};

/** A small thumbnail of a chat image (composer chip, transcript). A file that cannot be shown
 *  (moved, outside the asset scope) falls back to an icon; the name stays readable elsewhere. */
export function ChatImageThumb(props: Props) {
  const followed = useChatFollowed(props.chatId);
  // one that failed before the owner could be asked is tried again when it can
  return <Thumb key={String(followed)} {...props} />;
}

function Thumb({ path, className, chatId }: Props) {
  const root = useWorkspaceRoot();
  const [failed, setFailed] = useState(false);
  const [fetched, setFetched] = useState<string | null>(null);
  const src = fetched ?? srcOf(root, path);
  async function onError() {
    setFailed(true);
    const picture = chatId && !fetched ? await remotePicture(chatId, path) : null;
    if (!picture) return;
    setFetched(picture);
    setFailed(false);
  }
  if (!src || failed)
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
      onError={() => void onError()}
      className={`object-cover ${className ?? ""}`}
    />
  );
}
