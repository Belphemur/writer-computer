// The one place Pele (the Mermaid renderer) is imported: it loads on the first diagram a note
// shows, not at startup (SPECs/pele-diagrams-spec.md "Lazy loading").
import { lazyLibrary } from "@/lib/lazy-library";

export const peleLibrary = lazyLibrary("pele", () => import("pele"));
