// The skills IPC: every wrapper goes through the generated bindings (`describeFeatureIpc` pins the
// route, the command set, the argument names and values).
// @vitest-environment jsdom
import { describeFeatureIpc } from "@tests/helpers/feature-ipc";
import manifest from "../feature.json";
import * as ipc from "../web/ipc";

// the live check and Create are given names only
const CHECK: ipc.CheckDraft = {
  name: "n1",
  description: "d1",
  place: "p1",
  instructions: "i1",
  scripts: true,
  references: false,
  assets: true,
  secrets: ["S_ONE"],
  folders: ["~/.aws"],
  readOnly: [],
};
const ANSWER: ipc.ReviewAnswer = {
  id: "review-1",
  chat: null,
  allow: true,
  always: false,
};

describeFeatureIpc({
  id: manifest.id,
  commands: manifest.rust.commands,
  calls: {
    skills_inventory: { call: () => ipc.skillsInventory(), args: {} },
    skills_check: { call: () => ipc.skillsCheck(CHECK), args: { form: CHECK } },
    skills_create: { call: () => ipc.skillsCreate(CHECK), args: { form: CHECK } },
    skills_form_folders: {
      call: () => ipc.skillsFormFolders(["~/.aws"]),
      args: { lines: ["~/.aws"] },
    },
    skills_set_enabled: {
      call: () => ipc.skillsSetEnabled("scope1", "dir1", "name1", true),
      args: { scope: "scope1", dir: "dir1", name: "name1", on: true },
    },
    skills_delete: { call: () => ipc.skillsDelete("dir2"), args: { dir: "dir2" } },
    skills_move_to_agents: { call: () => ipc.skillsMoveToAgents("dir3"), args: { dir: "dir3" } },
    skills_remove_claude_copy: {
      call: () => ipc.skillsRemoveClaudeCopy("dir4"),
      args: { dir: "dir4" },
    },
    skills_secret_names: {
      call: () => ipc.skillsSecretNames("chat-1"),
      args: { chatId: "chat-1" },
    },
    skills_reveal: {
      call: () => ipc.skillsReveal("global", "dir9", true),
      args: { scope: "global", dir: "dir9", file: true },
    },
    skills_review_get: {
      call: () => ipc.skillsReviewGet("review-1", "chat-1"),
      args: { id: "review-1", chatId: "chat-1" },
    },
    skills_allowances: { call: () => ipc.skillsAllowances(), args: {} },
    skills_allowance_revoke: {
      call: () => ipc.skillsAllowanceRevoke("k1"),
      args: { key: "k1" },
    },
    skills_open_secret_entry: {
      call: () => ipc.skillsOpenSecretEntry("review-1", "S_ONE", "chat-1"),
      args: { reviewId: "review-1", name: "S_ONE", chatId: "chat-1" },
    },
    skills_form_secret_entry: {
      call: () => ipc.skillsFormSecretEntry("S_ONE"),
      args: { name: "S_ONE" },
    },
    skills_claude_folder_plan: { call: () => ipc.skillsClaudeFolderPlan(), args: {} },
    skills_claude_folder_apply: {
      call: () => ipc.skillsClaudeFolderApply([".claude/skills"]),
      args: { confirmed: [".claude/skills"] },
    },
    skills_review_answer: {
      call: () => ipc.skillsReviewAnswer(ANSWER),
      args: { answer: ANSWER },
    },
  },
});
