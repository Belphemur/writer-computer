// The heading-colors feature (spec `SPECs/heading-colors-spec.md`, ADR 2026-11-30 "color editor
// headings from the accent"): the accent ramp over the editor's heading lines, overridable per
// level. Import-light on purpose (host rule, SPECs/builtin-plugins-spec.md 7.5): the ramp CSS,
// the settings sync and the Settings page are lazy chunks behind the imports below.
import { defineFeature } from "@/lib/features/registry";
import manifest from "../feature.json";

export default defineFeature({
  id: manifest.id,
  contributes: {
    settingsSection: {
      id: "heading-colors.section",
      label: "Heading colors",
      order: 47,
      load: () =>
        import("./components/heading-colors-section").then((m) => ({
          default: m.HeadingColorsSection,
        })),
    },
  },
  activate: (ctx) => import("./apply").then((m) => m.apply(ctx)),
});
