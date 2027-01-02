// A step of a server's setup that was asked for from elsewhere (the pane's "Sign in"): Settings > Server
// opens it once it has its rows. It is asked for once, and forgotten when it was looked at.
import { create } from "zustand";

export const useAskedMcp = create<{ hostId: string | null }>(() => ({ hostId: null }));

export const askForMcp = (hostId: string): void => useAskedMcp.setState({ hostId });
export const mcpAskSeen = (): void => useAskedMcp.setState({ hostId: null });
