// The ownership chip and handoff actions for a chat owned by another device
// (`SPECs/server-mode-spec.md` §3.4): Local is absent, `On <host>` with a live dot while
// following, `Owned by <device>` read-only when unreachable; Take over with one pending label.
import { cancelPendingRemote, remoteChipInfo, takeOverRemoteChat } from "../stores/remote-chat";
import type { Chat } from "../lib/transcript";

export function RemoteChatBar({ chat }: { chat: Chat }) {
  const info = remoteChipInfo(chat);
  // a chat on its way to a server has no owner to name yet
  if (!info && !chat.remotePending) return null;
  const online = info?.state === "remote-online";
  const name = info?.ownerName ?? info?.hostName ?? info?.ownerDeviceId;
  const hostName = info?.hostName ?? name;
  const takingOver =
    chat.remotePending === "taking-over" || chat.remotePending === "cancelling-take-over";
  const cancelling = chat.remotePending === "cancelling-take-over";
  const moving = chat.remotePending === "moving-to-server";
  const label = takingOver
    ? "Taking over…"
    : moving
      ? "Moving to server…"
      : online
        ? `On ${hostName}`
        : `Owned by ${name}`;
  return (
    <div
      data-agent-ownership-chip
      data-remote-state={online ? "remote-online" : "remote-offline"}
      className="flex shrink-0 items-center gap-2 border-b border-[var(--line-subtler)] px-3 py-1.5 text-[12px] text-[var(--text-muted)]"
    >
      <span className="min-w-0 flex-1 truncate" data-test="ownership-chip-label">
        {label}
      </span>
      {online && chat.remoteFollowing && !takingOver && !moving && (
        <span
          aria-label="Live"
          data-agent-live-dot
          className="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)]"
        />
      )}
      {takingOver ? (
        <button
          type="button"
          data-test="ownership-cancel"
          disabled={cancelling}
          onClick={() => void cancelPendingRemote(chat.chatId)}
          className="rounded-md border border-[var(--border-color)] px-2 py-0.5 text-[12px] text-[var(--text-primary)] disabled:opacity-50"
        >
          {cancelling ? "Cancelling…" : "Cancel"}
        </button>
      ) : (
        online &&
        !moving && (
          <button
            type="button"
            data-test="ownership-take-over"
            disabled={takingOver || moving}
            onClick={() => void takeOverRemoteChat(chat.chatId)}
            className="rounded-md border border-[var(--border-color)] px-2 py-0.5 text-[12px] text-[var(--text-primary)] disabled:opacity-50"
          >
            Take over
          </button>
        )
      )}
      {chat.remoteError && (
        <span role="alert" data-test="ownership-error" className="max-w-[12rem] truncate">
          {chat.remoteError}
        </span>
      )}
    </div>
  );
}
