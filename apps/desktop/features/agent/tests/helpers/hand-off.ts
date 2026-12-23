import type { HandOff } from "@features/agent/web/lib/events";

/** What a fake client answers a send, a Stop or a close with. */
export const handOff = (stopped = false, dropped: string[] = []): HandOff => ({ stopped, dropped });
