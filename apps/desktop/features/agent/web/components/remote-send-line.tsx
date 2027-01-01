import {
  cancelRemoteSend,
  dismissRemoteSend,
  useRemoteSend,
  type RemoteSend,
} from "@features/agent/web/stores/remote-send";

const BUTTON = "shrink-0 rounded px-1 hover:bg-[var(--item-hover-bg)] hover:text-text-primary";

function textOf(send: RemoteSend): string {
  if (send.state === "back") return send.problem;
  if (send.state === "edited") return "Sent. Your edit is still here.";
  return send.percent === null ? "Sending…" : `Uploading ${send.percent}%`;
}

/** Under the composer of a followed chat: how far the message on its way is, with its Cancel, or why
 *  there is still text in the composer. */
export function RemoteSendLine({ chatId }: { chatId: string }) {
  const send = useRemoteSend(chatId);
  if (!send) return null;
  const sending = send.state === "sending";
  return (
    <p
      role={send.state === "back" ? "alert" : "status"}
      data-agent-remote-send={send.state}
      className="mx-3 -mt-1 mb-2 flex items-start gap-2 text-[11.5px] text-text-muted"
    >
      <span className="min-w-0 flex-1">{textOf(send)}</span>
      {sending ? (
        <button type="button" className={BUTTON} onClick={() => void cancelRemoteSend(chatId)}>
          Cancel
        </button>
      ) : (
        <button
          type="button"
          aria-label="Dismiss"
          className={BUTTON}
          onClick={() => dismissRemoteSend(chatId)}
        >
          ×
        </button>
      )}
    </p>
  );
}
