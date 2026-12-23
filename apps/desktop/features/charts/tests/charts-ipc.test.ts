// The charts IPC: the manifest, the generated bindings and the typed client name the same command,
// called as `plugin:charts|chart_table` with the argument name the Rust command reads.
// @vitest-environment jsdom
import { describeFeatureIpc } from "@tests/helpers/feature-ipc";
import manifest from "../feature.json";
import * as ipc from "../web/ipc";

describeFeatureIpc({
  id: manifest.id,
  commands: manifest.rust.commands,
  calls: {
    chart_table: { call: () => ipc.chartTable("p1.chart"), args: { path: "p1.chart" } },
  },
});
