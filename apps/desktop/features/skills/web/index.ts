// The skills feature (ADR 2026-12-02, spec `SPECs/agent-skills-spec.md`): Settings > Agent > Skills,
// the New skill form, and the cards under the agent's skill tool calls (the `agentToolCards`
// point: the agent pane mounts the card of a command of Writer's server, never this feature by
// name). The rules and the writes are the Rust half (`../rust/`); this file is loaded at startup,
// so it imports only `defineFeature`, the manifest, `import()` thunks and the dependency-free
// marker parser `lib/outcome.ts`.
import { createElement, useEffect, useState, type ComponentType } from "react";
import { defineFeature } from "@/lib/features/registry";
import type { ToolCardProps } from "@/lib/features/agent-tool-cards";
import manifest from "../feature.json";
import { outcomeFacts, outcomeLineOf, parseOutcome } from "./lib/outcome";

export const SKILLS_SECTION_ID = "skills";

/** The commands of Writer's server these cards are for: the feature's own CLI commands that wait
 *  for the user, from the manifest (`rust.cliCommands`) minus the one that only lists. */
const CARD_COMMANDS = manifest.rust.cliCommands.filter((c) => c !== "skill_list");

/** A card whose chunk loads when it first renders. */
function lazyCard(): ComponentType<ToolCardProps> {
  return function LazyCard(props: ToolCardProps) {
    const [Card, set] = useState<ComponentType<ToolCardProps> | null>(null);
    useEffect(() => {
      let live = true;
      void import("./components/skill-cards").then((m) => live && set(() => m.SkillToolCard));
      return () => {
        live = false;
      };
    }, []);
    return Card ? createElement(Card, props) : null;
  };
}

export default defineFeature({
  id: manifest.id,
  contributes: {
    settingsSection: {
      id: SKILLS_SECTION_ID,
      label: "Skills",
      order: 31,
      load: () => import("./components/skills-section").then((m) => ({ default: m.SkillsSection })),
    },
    agentToolCards: [
      {
        id: "skills.tool-cards",
        commands: CARD_COMMANDS,
        Card: lazyCard(),
        // a shell call that is not a bare `writer` call still ends with the outcome marker; only a
        // review is taken from it, since its card reads everything it shows from the app by id
        // `run_python` hands a skill's script to `skill_run`: its review answers in that result
        resultCommands: ["run_python"],
        commandOfResult: (result) => {
          const o = parseOutcome(result);
          return o?.status === "review" ? o.tool : undefined;
        },
        // a review waits on its id (a marker without one waits for nothing: its card could not
        // read it); the pane pins one card per id until it is answered
        waiting: (result) => {
          const o = parseOutcome(result);
          return o?.status === "review" ? (o.reviewId ?? null) : null;
        },
        waitingLabel: "Waiting for your review",
        // the `writer-skill` line ends every skill tool's result: the row hides it, shows its facts
        resultMarker: { lineOf: outcomeLineOf, facts: outcomeFacts },
      },
    ],
  },
});
