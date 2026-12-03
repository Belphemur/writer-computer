// The id of the chat a transcript belongs to, for the cards under its tool calls that must answer
// in that chat (a skill's review binds its approval to it). `null` outside a chat.
import { createContext, useContext } from "react";

export const ChatIdContext = createContext<string | null>(null);

export const useChatId = (): string | null => useContext(ChatIdContext);
