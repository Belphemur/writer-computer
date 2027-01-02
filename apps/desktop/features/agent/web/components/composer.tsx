import { isolateHistory } from "@codemirror/commands";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type DragEvent } from "react";
import { showEditorNotice } from "@/components/editor-area/editor-notice-store";
import { mentionInDraft, quoteDroppedSelections } from "@features/agent/web/lib/attach-notes";
import { selectionDropOf, selectionDropOfDrag } from "@features/agent/web/lib/selection";
import { hasEditorDragSource } from "@/lib/editor-drag-source";
import {
  decideAgentPermission,
  hasPendingAgentPermission,
  addAgentDraftImages,
  loadAgentSkills,
  openAgentSecretEntryWithValue,
  removeQueuedMessage,
  sendAgentMessage,
  sendAgentNow,
  setAgentDraft,
  stopAgent,
  draftFileCount,
} from "@features/agent/web/hooks/agent-api";
import {
  useActiveNoteRelative,
  useAttachActiveNoteSetting,
  useBranchLoad,
  useCliCatalog,
  useDiskSkills,
  useFocusComposerTick,
  type Chat,
  type Draft,
} from "@features/agent/web/hooks/use-agent";
import type { ChatId, ContextRef } from "@features/agent/web/lib/events";
import { alwaysChoice, alwaysTooLong } from "@features/agent/web/lib/tool-kinds";
import {
  searchMentions,
  specialMentions,
  mentionToken,
  middleTruncate,
  pickLabel,
  unattachedMentions,
  toContextRef,
  type MentionCandidate,
} from "@features/agent/web/lib/mentions";
import {
  attachChatFiles,
  fileToBase64,
  isChatFileRef,
  type ChatFileSource,
} from "@features/agent/web/lib/chat-files";
import { pdfPagesIo } from "@features/agent/web/lib/pdf-pages";
import { registerChatImageTarget } from "@features/agent/web/lib/chat-image-target";
import { registerComposerHandle } from "@features/agent/web/lib/composer-handle";
import { stripQuotes } from "@features/agent/web/lib/inline-quote";
import { findSecrets, removeMatch, type SecretMatch } from "@features/agent/web/lib/secret-scan";
import { chatHistoryClient } from "@features/agent/web/lib/chat-history-client";
import { useModelRefusal } from "@features/agent/web/hooks/use-enabled-agent-models";
import {
  canStop,
  isBusy,
  isComposerDisabled,
  takesRemoteMessage,
} from "@features/agent/web/lib/reduce";
import { CHAT_OWNERSHIP_REFUSED_NOTICE } from "@features/agent/web/stores/agent-store";
import { selectRemoteWaits, useRemoteCards } from "@features/agent/web/stores/remote-cards";
import { useIsSendingRemote } from "@features/agent/web/stores/remote-send";
import {
  SLASH_EMPTY_TEXT,
  SOURCE_LABEL,
  loadedLabel,
  filterSlash,
  slashKey,
  mergeSlashItems,
} from "@features/agent/web/lib/slash-commands";
import { applyTrigger, findTrigger, type Trigger } from "@features/agent/web/lib/trigger";
import { getWorkspaceRoot } from "@/hooks/workspace-api";
import { keyedQueue } from "@/lib/keyed-queue";
import { getRelativePath } from "@/lib/paths";
import { fuzzySearch } from "@/lib/tauri";
import { ComposerActions } from "./composer-actions";
import { insertQuotesInView } from "./composer-quotes";
import { ContextChips } from "./context-chips";
import { RemoteSendLine } from "./remote-send-line";
import { SecretHoldBar } from "./secret-hold-bar";
import { SuggestionMenu, type Suggestion } from "./suggestion-menu";
import { pillRanges, type PillContext } from "@features/agent/web/lib/pill";
import { useShowsBranchCard } from "./branch-summary-card";
import { useComposerView } from "./use-composer-view";
import { useFocusOnTick } from "./use-focus-on-tick";
import { useLoadSkillsOnMount } from "./use-load-skills";

const EMPTY: Draft = { text: "", mentions: [], activeNote: true };

type Menu =
  | { kind: "mention"; trigger: Trigger; items: MentionCandidate[]; active: number }
  | { kind: "slash"; trigger: Trigger; active: number };

/** Identifies a token, so a dismissed menu stays closed until the caret moves to another one. */
const tokenKey = (t: Trigger) => `${t.char}${t.start}:${t.query}`;

export function placeholder(chat: Chat, startsBranch: boolean): string {
  // a remote-owned chat shows the follow/handoff state first (spec 3.4)
  if (chat.remotePending === "taking-over" || chat.remotePending === "cancelling-take-over")
    return "Taking over…";
  if (chat.remotePending === "moving-to-server") return "Moving to server…";
  if (chat.remoteInfo) {
    if (takesRemoteMessage(chat)) return "Message this chat, @ to add context";
    const why = chat.remoteFollowing && chat.remoteTakes?.noMessages;
    if (why) return why;
    if (chat.remoteInfo.state === "remote-online")
      return chat.remoteFollowing && !chat.remoteTakes
        ? "Update the server to reply from here."
        : "Follow only — Take over to reply";
    return `Owned by ${chat.remoteInfo.ownerName ?? chat.remoteInfo.ownerDeviceId}`;
  }
  // a chat handed to another device is read-only here: the composer shows the refusal notice
  if (chat.ownershipRefused) return CHAT_OWNERSHIP_REFUSED_NOTICE;
  if (chat.noteMissing) return "The chat note is gone: save it as a new note above";
  // a branched chat's first message: the summary above is the context, the user writes the ask
  if (startsBranch && chat.state === "idle" && chat.turns.length === 0) {
    return "Write a message to start the chat";
  }
  switch (chat.state) {
    case "cancelling":
      return "Stopping…";
    case "reconnecting":
      return "Reconnecting…";
    case "error":
      return isComposerDisabled(chat) ? "Fix the problem above to continue" : "Ask anything";
    case "running":
      // a permission card owns Cmd+Enter (allow once), so the steer hint waits for it to close
      return "Enter sends at the next step, Cmd+Enter sends now (stops the current step)";
    default:
      return "Ask anything, @ to add context, / for commands";
  }
}

const { run: attachInOrder } = keyedQueue<ChatId>();

export function Composer({
  chat,
  draft = EMPTY,
  hasQueued = false,
}: {
  chat: Chat;
  draft?: Draft;
  hasQueued?: boolean;
}) {
  const chatId = chat.chatId;
  const listId = useId();
  const [menu, setMenu] = useState<Menu | null>(null);
  const searchSeq = useRef(0);
  const dismissed = useRef<string | null>(null);
  const wrapRef = useRef<HTMLDivElement>(null);
  /** Tokens whose "not attached" hint the user closed (the hint never blocks sending). */
  const [hintClosed, setHintClosed] = useState<ReadonlySet<string>>(new Set());
  const focusTick = useFocusComposerTick();
  /** A message held back because it holds a token (`findSecrets`): nothing is sent until the
   *  person chooses. It is dropped when the text changes, and the check runs again on the next send. */
  const [held, setHeld] = useState<{ matches: SecretMatch[]; now: boolean; text: string } | null>(
    null,
  );

  const activeNote = useActiveNoteRelative();
  const attachByDefault = useAttachActiveNoteSetting();
  const disk = useDiskSkills(chat.projectPath, chat.backendId);
  const catalog = useCliCatalog();
  useLoadSkillsOnMount(chat.projectPath, chat.backendId);
  const allSlash = useMemo(
    () => mergeSlashItems(disk?.items ?? [], chat.session, catalog),
    [disk?.items, chat.session, catalog],
  );
  const slashItems = useMemo(
    () => (menu?.kind === "slash" ? filterSlash(allSlash, menu.trigger.query) : []),
    [allSlash, menu],
  );
  const slashSuggestions: Suggestion[] = slashItems.map((i) => ({
    id: slashKey(i),
    label: `/${i.name}`,
    argumentHint: i.argumentHint,
    detail: i.shadowed
      ? "Hidden by the Writer command of the same name"
      : i.description || (i.kind === "skill" ? "Skill" : "Command"),
    icon: "/",
    tag: SOURCE_LABEL[i.source],
    status: loadedLabel(i) || undefined,
  }));
  // Writer's own rows are always there, so "nothing found" is about the skills and CLI commands.
  const slashEmpty = allSlash.some((i) => i.source !== "writer")
    ? "No matching commands"
    : disk?.status === "loading"
      ? "Loading skills…"
      : SLASH_EMPTY_TEXT;

  // Files: paste and a browser drag (images, PDFs), Finder files and folders (OS drop) and vault
  // files and folders (sidebar drag). Images and PDFs become block chips, any other file or folder
  // the `@` mention chip; one that is refused (type, size, pages, secret name) is a notice.
  const projectPath = chat.projectPath;
  const [dropOver, setDropOver] = useState(false);
  const attachFiles = useCallback(
    // each counts the files that the paste or drop before it attached
    (sources: readonly ChatFileSource[]) =>
      attachInOrder(chatId, async () => {
        const root = getWorkspaceRoot();
        const resolved = sources.map((s) =>
          s.kind === "vault" && root ? { ...s, path: getRelativePath(s.path, root) } : s,
        );
        const { refs, mentions, notices } = await attachChatFiles(resolved, {
          projectPath,
          attached: draftFileCount(chatId),
          saveImage: chatHistoryClient.saveImage,
          importFile: chatHistoryClient.importFile,
          readBase64: fileToBase64,
          pdfPages: pdfPagesIo(root),
        });
        if (refs.length > 0) addAgentDraftImages(chatId, refs);
        mentionInDraft(chatId, mentions);
        if (notices.length > 0) showEditorNotice(notices.join("\n"));
      }),
    [chatId, projectPath],
  );
  // Text dragged out of a note (HTML5 drag, its source on the drag) is quoted into the text at the
  // drop point as "Add selection to chat" does: the same entry, never a second path, one block
  // per dragged range. Any other drop
  // (and a source that cannot be pinned: another vault) is left to the editor. `enter` counts
  // dragenter/dragleave pairs so the highlight does not flicker over children (WebKit).
  const dragDepth = useRef(0);
  const selectionDrop = {
    onDragEnter: (e: DragEvent<HTMLElement>) => {
      if (!hasEditorDragSource(e.dataTransfer)) return;
      dragDepth.current += 1;
      setDropOver(true);
    },
    onDragOver: (e: DragEvent<HTMLElement>) => {
      if (hasEditorDragSource(e.dataTransfer)) e.preventDefault();
    },
    onDragLeave: (e: DragEvent<HTMLElement>) => {
      if (!hasEditorDragSource(e.dataTransfer)) return;
      dragDepth.current = Math.max(0, dragDepth.current - 1);
      if (dragDepth.current === 0) setDropOver(false);
    },
    onDrop: (e: DragEvent<HTMLElement>) => {
      dragDepth.current = 0;
      if (!hasEditorDragSource(e.dataTransfer)) return;
      setDropOver(false);
      const drop = selectionDropOf(e.dataTransfer, getWorkspaceRoot());
      if (!quoteDroppedSelections(drop, { x: e.clientX, y: e.clientY })) return;
      e.preventDefault();
    },
  };
  const latestAttach = useRef(attachFiles);
  latestAttach.current = attachFiles;
  useEffect(
    () =>
      registerChatImageTarget({
        contains: (x, y) => {
          const r = wrapRef.current?.getBoundingClientRect();
          return !!r && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
        },
        attach: (sources) => void latestAttach.current(sources),
        setOver: setDropOver,
        dropEditorText: (point, drag) =>
          void quoteDroppedSelections(selectionDropOfDrag(drag, getWorkspaceRoot()), point),
      }),
    [],
  );

  const disabled = isComposerDisabled(chat);
  // a branched chat cannot send until its summary exists: typing is free, Send waits
  const showsBranchCard = useShowsBranchCard(chatId);
  const waitingForSummary = useBranchLoad(chatId)?.status === "loading";
  const busy = isBusy(chat);
  // one at a time: the text stays in the composer, as it is, until the server has it (once the chat is
  // this device's the composer is the user's again)
  const sending = useIsSendingRemote(chatId) && chat.ownershipRefused === true;
  // a run of the chat that goes on after its turn is stopped by Stop too
  const stoppable = canStop(chat, useRemoteCards(selectRemoteWaits(chatId)));
  const text = draft.text;
  // the picture stays in the draft: another model takes it
  const cannotRead = useModelRefusal(chatId, draft.mentions);

  /** What the pills of the draft are checked against: the attached refs (the active note's
   *  included) and the known skills (undefined until some are listed: nothing is judged). */
  const pills = useMemo<PillContext>(
    () => ({
      refs: [
        ...(activeNote ? [{ kind: "active-note" as const, path: activeNote, inline: false }] : []),
        ...draft.mentions,
      ],
      skills:
        allSlash.length > 0 ? new Set(allSlash.map((i) => i.invoke.toLowerCase())) : undefined,
    }),
    [activeNote, draft.mentions, allSlash],
  );

  /** Opens, updates or closes the menu for the token the caret is in. */
  function refresh(value: string, caret: number, isComposing = false) {
    // A pill the caret touches is a finished reference, not a token being typed: no menu for it.
    const onPill = pillRanges(value, pills).some(
      (p) => p.model.attached && caret >= p.from && caret <= p.to,
    );
    const trigger = onPill ? null : findTrigger(value, caret, isComposing);
    if (!trigger || dismissed.current === tokenKey(trigger)) {
      if (!trigger) dismissed.current = null;
      searchSeq.current++;
      setMenu(null);
      return;
    }
    if (
      menu &&
      menu.trigger.char === trigger.char &&
      tokenKey(menu.trigger) === tokenKey(trigger)
    ) {
      if (menu.trigger.end !== trigger.end) setMenu({ ...menu, trigger } as Menu);
      return;
    }
    if (trigger.char === "@") {
      const seq = ++searchSeq.current;
      setMenu({ kind: "mention", trigger, items: [], active: 0 });
      void searchMentions(trigger.query, fuzzySearch)
        .then((items) => {
          if (seq === searchSeq.current)
            setMenu((m) => (m?.kind === "mention" ? { ...m, items, active: 0 } : m));
        })
        .catch(() => {
          if (seq === searchSeq.current) setMenu(null);
        });
      return;
    }
    searchSeq.current++;
    // Opening the menu re-reads the skills on disk (they may have changed); the cache shows meanwhile.
    if (menu?.kind !== "slash") void loadAgentSkills(chat.projectPath, chat.backendId);
    setMenu({ kind: "slash", trigger, active: 0 });
  }

  function closeMenu() {
    if (menu) dismissed.current = tokenKey(menu.trigger);
    searchSeq.current++;
    setMenu(null);
  }

  /** Puts `replacement` in place of the token under the caret and the caret after it. One
   *  isolated history event, so Cmd+Z right after a pick gives the typed token back. The refs go
   *  to the store first; the editor's change then reconciles them with the new text. */
  function replaceToken(t: Trigger, replacement: string, extra: Partial<Draft> = {}) {
    const v = view.current;
    if (!v) return;
    const before = v.state.doc.toString();
    const next = applyTrigger(before, t, replacement);
    setAgentDraft(chatId, extra);
    searchSeq.current++;
    setMenu(null);
    v.dispatch({
      changes: { from: 0, to: before.length, insert: next.text },
      selection: { anchor: next.caret },
      userEvent: "input.complete",
      annotations: isolateHistory.of("full"),
    });
    v.focus();
  }

  function pickMention(c: MentionCandidate) {
    if (menu?.kind !== "mention") return;
    const label = c.kind === "active-note" ? undefined : pickLabel(c, draft.mentions);
    const ref = toContextRef(c, label);
    if (c.kind === "active-note") {
      // The same chip the pane attaches by default; picking brings it back after it was removed.
      // With the default off there is no automatic chip, so the pick adds an explicit one.
      const mentions: ContextRef[] = attachByDefault
        ? draft.mentions
        : [...draft.mentions.filter((m) => m.kind !== "active-note"), ref];
      replaceToken(menu.trigger, "@activenote", { mentions, activeNote: true });
      return;
    }
    const exists = draft.mentions.some(
      (m) => m.kind === ref.kind && "path" in m && "path" in ref && m.path === ref.path,
    );
    const mentions: ContextRef[] = exists ? draft.mentions : [...draft.mentions, ref];
    replaceToken(menu.trigger, mentionToken(label ?? c.path), { mentions });
  }

  function pickSlash(s: Suggestion) {
    if (menu?.kind !== "slash") return;
    const item = slashItems.find((i) => slashKey(i) === s.id);
    if (item) replaceToken(menu.trigger, `/${item.invoke}`);
  }

  // Shortcuts (`@activenote`) come first, then folders and notes from the search.
  const mentionCandidates: MentionCandidate[] =
    menu?.kind === "mention"
      ? [...specialMentions(menu.trigger.query, activeNote), ...menu.items]
      : [];
  const mentionSuggestions: Suggestion[] =
    menu?.kind === "mention"
      ? mentionCandidates.map((c) => ({
          id: `${c.kind}:${c.path}`,
          label: c.label,
          detail: middleTruncate(c.detail),
          title: c.path,
          icon: c.kind === "folder" ? "▸" : c.kind === "active-note" ? "@" : "·",
        }))
      : [];
  const suggestions = menu?.kind === "slash" ? slashSuggestions : mentionSuggestions;

  function pickActive() {
    if (!menu) return;
    if (menu.kind === "mention") {
      const c = mentionCandidates[menu.active];
      if (c) pickMention(c);
    } else {
      const s = slashSuggestions[menu.active];
      if (s) pickSlash(s);
    }
  }

  const unattached =
    menu?.kind === "mention"
      ? []
      : unattachedMentions(stripQuotes(text), draft.mentions).filter((t) => !hintClosed.has(t));

  /** Sends the message, or holds it when it holds a token (checked here, locally, and never
   *  logged). `anyway` is the person's "Send anyway". */
  function dispatch(now: boolean, anyway = false) {
    // with no text, "send now" is about the queued message, not this draft
    if ((cannotRead || sending) && text.trim()) return;
    if (!anyway) {
      const matches = findSecrets(text);
      if (matches.length > 0) {
        setMenu(null);
        setHeld({ matches, now, text });
        return;
      }
    }
    setMenu(null);
    setHeld(null);
    void (now ? sendAgentNow(text) : sendAgentMessage(text));
  }

  function send() {
    if (!text.trim() || disabled || waitingForSummary) return;
    dispatch(false);
  }

  /** "Save as secret": the first token moves into the secret-entry window and out of the message. */
  async function saveHeldAsSecret() {
    const match = held?.matches.find((m) => m.savable);
    if (!match) return;
    const error = await openAgentSecretEntryWithValue(
      chat.projectPath ?? null,
      match.suggestedName,
      match.value,
    );
    if (error) {
      showEditorNotice(error);
      return;
    }
    setHeld(null);
    setAgentDraft(chatId, { text: removeMatch(text, match) });
  }

  /** Composer keys; true when consumed. Everything else reaches the editor's own keymap
   *  (arrows and Backspace over whole pills, undo, Shift+Enter for a newline). */
  function onKey(e: KeyboardEvent): boolean {
    const mod = e.metaKey || e.ctrlKey;

    // Permission shortcuts work from the composer while a card is showing (spec 3.6).
    if (mod && hasPendingAgentPermission()) {
      const req = chat.pendingPermissions[0];
      if (req && e.key === "Enter") {
        e.preventDefault();
        // "always" never turns into another answer: a card that cannot save it (its hint says why)
        // waits for the user's own choice
        if (e.shiftKey && alwaysTooLong(req.suggestions)) return true;
        const always = e.shiftKey ? alwaysChoice(req.suggestions) : undefined;
        void decideAgentPermission(
          req.requestId,
          "allow",
          always?.persist,
          undefined,
          always?.rules,
        );
        return true;
      }
      if (req && e.key === "Backspace") {
        e.preventDefault();
        void decideAgentPermission(req.requestId, "deny");
        return true;
      }
    }

    if (menu && suggestions.length > 0) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const d = e.key === "ArrowDown" ? 1 : -1;
        setMenu({
          ...menu,
          active: (menu.active + d + suggestions.length) % suggestions.length,
        } as Menu);
        return true;
      }
      if (e.key === "Enter" || e.key === "Tab") {
        e.preventDefault();
        pickActive();
        return true;
      }
    }

    if (e.key === "Escape") {
      // In order: close an open menu, drop the token bar, clear a queued chip, stop the turn,
      // return to the editor.
      e.preventDefault();
      if (held) {
        e.stopPropagation();
        setHeld(null);
      } else if (menu) {
        e.stopPropagation();
        closeMenu();
      } else if (hasQueued) {
        void removeQueuedMessage(chatId);
      } else if (busy && chat.state !== "cancelling") {
        // a turn only: Escape also hands focus back to the editor, so it never ends a late run
        void stopAgent();
      } else {
        view.current?.contentDOM.blur();
        document.querySelector<HTMLElement>(".cm-content:not([data-agent-composer])")?.focus();
      }
      return true;
    }

    if (e.key === "Enter" && !e.shiftKey && !mod) {
      e.preventDefault();
      send();
      return true;
    }

    // Cmd+Enter: send now, into the running turn (a plain send when idle). A pending permission
    // card took the chord above.
    if (e.key === "Enter" && mod && !e.shiftKey) {
      e.preventDefault();
      if (disabled || waitingForSummary) return true;
      dispatch(true);
      return true;
    }

    // Backspace at the very start removes the last image chip, like a pill.
    if (e.key === "Backspace" && !mod) {
      const sel = view.current?.state.selection.main;
      if (sel && sel.empty && sel.head === 0) {
        const last = [...draft.mentions].reverse().find(isChatFileRef);
        if (last) {
          e.preventDefault();
          setAgentDraft(chatId, { mentions: draft.mentions.filter((m) => m !== last) });
          return true;
        }
      }
    }

    if (e.key === "ArrowUp" && text === "" && !mod) {
      const last = [...chat.turns].reverse().find((t) => t.user)?.user;
      if (last) {
        e.preventDefault();
        setAgentDraft(chatId, { text: last.text });
        return true;
      }
    }
    return false;
  }

  const { host, view, contentRef } = useComposerView({
    text,
    pills,
    disabled,
    locked: sending,
    placeholder: placeholder(chat, showsBranchCard),
    aria: {
      "aria-autocomplete": "list",
      "aria-haspopup": "listbox",
      ...(menu ? { "aria-controls": listId } : {}),
      ...(menu && suggestions.length
        ? { "aria-activedescendant": `${listId}-${menu.active}` }
        : {}),
    },
    handlers: {
      onKey,
      onChange: (value, caret, isComposing) => {
        setAgentDraft(chatId, { text: value });
        refresh(value, caret, isComposing);
      },
      onImageFiles: (files) =>
        void attachFiles(files.map((file) => ({ kind: "file" as const, file }))),
      onCompositionStart: () => {
        closeMenu();
      },
      // Not when the whole window lost focus (switching apps): the menu is there on return.
      onBlur: () => {
        if (document.hasFocus()) closeMenu();
      },
      onCompositionEnd: () => {
        dismissed.current = null;
        const v = view.current;
        if (v) refresh(v.state.doc.toString(), v.state.selection.main.head);
      },
    },
  });
  useEffect(
    () =>
      registerComposerHandle(chatId, {
        insertQuotes: (sels, point) => {
          const v = view.current;
          if (v) insertQuotesInView(v, sels, point);
          return v !== null;
        },
      }),
    [chatId, view],
  );
  useFocusOnTick(contentRef, focusTick);
  const caretLeft = () => {
    const v = view.current;
    if (!v || !menu) return null;
    try {
      return v.coordsAtPos(menu.trigger.start)?.left ?? null;
    } catch {
      return null; // no layout (not rendered yet)
    }
  };

  return (
    <div ref={wrapRef} className="relative" {...selectionDrop}>
      {menu && (
        <SuggestionMenu
          id={listId}
          anchorRef={wrapRef}
          onDismiss={closeMenu}
          anchorX={caretLeft}
          watch={menu.trigger.start}
          hint={
            menu.kind === "slash" && !menu.trigger.atStart
              ? "Mid-message: referenced by name"
              : undefined
          }
          label={menu.kind === "mention" ? "Add context" : "Commands"}
          items={suggestions}
          emptyText={menu.kind === "slash" ? slashEmpty : undefined}
          activeIndex={menu.active}
          onPick={(s) => {
            if (menu.kind === "slash") pickSlash(s);
            else {
              const c = mentionCandidates.find((i) => `${i.kind}:${i.path}` === s.id);
              if (c) pickMention(c);
            }
          }}
        />
      )}
      <div
        data-agent-composer-box
        data-drop-active={dropOver || undefined}
        className="m-3 mt-2 rounded-xl border border-[var(--line-subtle)] bg-[var(--surface-input)] focus-within:border-[var(--focus-border)] data-[drop-active]:border-[var(--focus-border)]"
      >
        <ContextChips chatId={chatId} draft={draft} />
        <div
          ref={host}
          data-agent-composer-editor
          data-disabled={disabled || undefined}
          className="agent-composer-editor"
        />
        <ComposerActions
          chat={chat}
          chatId={chatId}
          // (a message to a followed chat waits for its turn there: it is no chip here)
          busy={busy && !chat.ownershipRefused}
          stoppable={stoppable}
          stopping={chat.state === "cancelling"}
          canSend={text.trim() !== "" && !disabled && !waitingForSummary && !cannotRead && !sending}
          sendHint={waitingForSummary ? "Waiting for the summary" : (cannotRead ?? undefined)}
          onSend={send}
        />
      </div>
      {held && held.text === text && (
        <SecretHoldBar
          matches={held.matches}
          onSave={() => void saveHeldAsSecret()}
          onSendAnyway={() => dispatch(held.now, true)}
          onEdit={() => {
            setHeld(null);
            view.current?.focus();
          }}
        />
      )}
      {chat.ownershipRefused && <RemoteSendLine chatId={chatId} />}
      {cannotRead && (
        <p
          role="status"
          data-agent-cannot-read
          className="mx-3 -mt-1 mb-2 text-[11.5px] text-text-muted"
        >
          {cannotRead}
        </p>
      )}
      {unattached.length > 0 && (
        <p
          role="status"
          data-agent-unattached-hint
          className="mx-3 -mt-1 mb-2 flex items-start gap-2 text-[11.5px] text-text-muted"
        >
          <span className="min-w-0 flex-1">
            {unattached[0]} is not attached: pick a note from the menu
            {unattached.length > 1 ? ` (and ${unattached.length - 1} more)` : ""}
          </span>
          <button
            type="button"
            aria-label="Dismiss"
            className="shrink-0 rounded px-1 hover:bg-[var(--item-hover-bg)] hover:text-text-primary"
            onClick={() => setHintClosed(new Set([...hintClosed, ...unattached]))}
          >
            ×
          </button>
        </p>
      )}
    </div>
  );
}
