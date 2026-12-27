// @vitest-environment jsdom
// One failure of a secret or folder command reads the same on every surface: in words, never with the
// code Rust puts in front.
import { describe, expect, it, vi } from "vite-plus/test";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import {
  configureAgentRuntimeForTests,
  useAgentStore,
} from "@features/agent/web/stores/agent-store";
import { createMockAgentClient, type Goldens } from "@features/agent/web/lib/mock-client";
import { goldens } from "@features/agent/tests/helpers/agent-goldens";
import { SecretStorage } from "@features/obsidian-host/web/host/api/secret-storage";
import { folderChoiceProblem } from "@/lib/folder-choices-client";
import { secretErrorText, secretSaveFailedText, sentSecretErrorText } from "@/lib/secrets-client";
import codes from "@shared/secret-errors.json";
import { setFeatureSecretsClient, useFeatureSecretsStore } from "@/stores/feature-secrets-store";

const client = createMockAgentClient({ goldens: goldens as unknown as Goldens });
const fails = (e: unknown) => async () => {
  throw e;
};

/** What Rust answers for a value a server may have stored. */
const LATE = `${codes.maybeStored}: the host did not answer in time`;

const SURFACES: Record<string, (e: unknown) => unknown> = {
  "the mapping": secretErrorText,
  "Settings > Features": async (e) => {
    setFeatureSecretsClient({ keysSet: fails(e), delete: fails(e), openEntry: fails(e) });
    await useFeatureSecretsStore.getState().enter("fixture", "features.fixture.key");
    return useFeatureSecretsStore.getState().errors.fixture;
  },
  "the plugin host's status": async (e) => {
    const storage = new SecretStorage();
    await storage.hydrate({ secretsLoad: fails(e), secretSet: fails(e), secretDelete: fails(e) });
    return storage.status.state === "unavailable" && storage.status.reason;
  },
  "a folder choice": folderChoiceProblem,
  "the composer's notice": (e) => {
    configureAgentRuntimeForTests({
      ...client,
      openSecretEntryWithValue: fails(e),
    });
    return useAgentStore.getState().openSecretEntryWithValue(null, "KEY", "synthetic");
  },
  "a secret card": (e) => {
    configureAgentRuntimeForTests({
      ...client,
      openSecretEntry: fails(e),
    });
    useAgentStore.setState({ activeChatId: "c-1" });
    return useAgentStore.getState().openSecretEntry("r-1", "KEY");
  },
};

const CASES: [unknown, string][] = [
  ["EINVAL: not a name", "not a name"],
  ["IO error: EIO: the keychain is locked", "the keychain is locked"],
  [new Error("EEXIST: it is there"), "it is there"],
  [{ message: "ENOENT: no such secret" }, "no such secret"],
  ["the server is away", "the server is away"],
  // nothing here sent a value to a server: none is spoken of
  [LATE, "the host did not answer in time"],
];

describe("a secret error", () => {
  for (const [surface, shown] of Object.entries(SURFACES))
    it(`reads the same in ${surface}`, async () => {
      vi.spyOn(console, "warn").mockImplementation(() => {});
      for (const [error, text] of CASES) expect(await shown(error)).toBe(text);
    });

  it("is silent for a folder the user declined", () => {
    expect(folderChoiceProblem("EPERM: not confirmed in the dialog")).toBeNull();
  });

  it("never says a value was not saved when that is not known", () => {
    for (const late of [LATE, `IO error: ${LATE}`]) {
      expect(sentSecretErrorText(late)).toBe("It may have been saved: check the server.");
      expect(secretSaveFailedText("KEY", late)).toBe(
        '"KEY" may have been saved: check the server.',
      );
    }
    expect(sentSecretErrorText("EIO: locked")).toBe("locked");
    expect(secretSaveFailedText("KEY", "EIO: locked")).toBe('"KEY" was not saved: locked');
  });
});
