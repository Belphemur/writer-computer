// The Excalidraw IPC: the manifest, the generated bindings and the typed client name the same command,
// called as `plugin:excalidraw|<command>` with the argument names the Rust command reads.
// @vitest-environment jsdom
import { describeFeatureIpc } from "@tests/helpers/feature-ipc";
import manifest from "../feature.json";
import * as ipc from "../web/ipc";

describeFeatureIpc({
  id: manifest.id,
  commands: manifest.rust.commands,
  calls: {
    drawing_new: { call: () => ipc.drawingNew("Notes"), args: { folder: "Notes" } },
  },
});
