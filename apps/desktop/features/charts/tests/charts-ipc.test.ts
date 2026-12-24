// The charts IPC: the manifest, the generated bindings and the typed client name the same commands,
// called as `plugin:charts|<command>` with the argument names the Rust commands read.
// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describeFeatureIpc } from "@tests/helpers/feature-ipc";
import { DESKTOP } from "@tests/helpers/import-graph";
import { expect, it } from "vite-plus/test";
import manifest from "../feature.json";
import * as ipc from "../web/ipc";

describeFeatureIpc({
  id: manifest.id,
  commands: manifest.rust.commands,
  calls: {
    chart_table: { call: () => ipc.chartTable("p1.chart"), args: { path: "p1.chart" } },
    chart_new: { call: () => ipc.chartNew("Notes"), args: { folder: "Notes" } },
  },
});

it("names every generated wire type for the rest of the web half", () => {
  const read = (file: string) =>
    readFileSync(resolve(DESKTOP, `features/charts/web/${file}.ts`), "utf8");
  const generated = [...read("bindings").matchAll(/^export type (\w+)/gm)].map((m) => m[1]);
  const named = /export type \{([^}]*)\}/.exec(read("ipc"))![1]!.match(/\w+/g);
  expect(named).toEqual(generated);
});
