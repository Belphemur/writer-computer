// The desktop Server feature (SPECs/server-mode-spec.md §5.2): Settings > Server lists the
// configured hosts and opens the setup dialog (Docker target → start and pair → agents → logins
// → done). Import-light: the page is a lazy chunk; every control call is on demand.
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";

export const SERVER_SECTION_ID = "server";

export default defineFeature({
  id: manifest.id,
  contributes: {
    settingsSection: {
      id: SERVER_SECTION_ID,
      label: "Server",
      order: 48,
      load: () => import("./components/server-section").then((m) => ({ default: m.ServerSection })),
    },
  },
});
