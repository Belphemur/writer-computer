import { afterEach, describe, expect, test } from "vite-plus/test";
import { useEditorStore } from "../src/stores/editor-store";
import { useSettingsStore } from "../src/stores/settings-store";

const PATH = "/vault/note.md";

function openNote(displayDate: string | null) {
  useEditorStore.setState({
    openFiles: new Map([
      [
        PATH,
        {
          path: PATH,
          frontmatter: "date: 2026-12-18",
          content: "",
          isLoading: false,
          displayDate,
        } as never,
      ],
    ]),
  });
}

afterEach(() => {
  useEditorStore.setState({ openFiles: new Map() });
  useSettingsStore.setState({ settings: {} });
});

describe("an open note's displayDate follows appearance.date-format (ADR 2026-12-19 §5)", () => {
  test("changing the format settings recomputes the header date without reloading the file", () => {
    useSettingsStore.setState({ settings: { "appearance.date-format": "iso" } });
    openNote("12-18");
    useSettingsStore.setState({
      settings: {
        "appearance.date-format": "custom",
        "appearance.date-format-custom": "DD/MM/YYYY",
      },
    });
    expect(useEditorStore.getState().openFiles.get(PATH)?.displayDate).toBe("18/12/2026");
  });
});
