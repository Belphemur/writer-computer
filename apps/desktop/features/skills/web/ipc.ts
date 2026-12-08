// The typed client of the skills feature's commands (Settings > Agent > Skills and the New skill
// form). The wire types come from the generated `bindings.ts` (tauri-specta, Rust half in
// `../rust/`), so a field change in Rust is a type error here; `tests/helpers/feature-ipc.ts`
// pins every wrapper to the bindings and the manifest. The one validator is Rust's: the form asks
// `skillsCheck` and shows what it answers.
import type * as wire from "./bindings";
import { commands } from "./bindings";

export type Finding = wire.Finding;
export type CheckDraft = wire.CheckDraft;
export type Checked = wire.Checked;
export type Preview = wire.Preview;
export type CardReason = wire.CardReason;
export type ReviewAnswer = wire.ReviewAnswer;
export type ReviewAnswered = wire.ReviewAnswered;
export type Created = wire.Created;
export type Folder = wire.Folder;
export type Allowance = wire.Allowance;
export type DiskSkill = wire.DiskSkill;
export type SkillRow = wire.SkillRow;
export type Inventory = wire.Inventory;
export type ClaudeTwin = wire.ClaudeTwin;
export type TwinRelation = wire.TwinRelation;
export type ClaudeFolderPending = wire.Pending;

/** Every skill Settings lists. */
export function skillsInventory(): Promise<Inventory> {
  return commands.skillsInventory();
}

/** What the validator says about the form as it stands, and the limits it shows; writes nothing.
 *  Takes names only: a secret's typed value never travels with the live check. */
export function skillsCheck(form: CheckDraft): Promise<Checked> {
  return commands.skillsCheck(form);
}

/** The form's folder lines resolved as a card shows them (the real folder, its mode, what is
 *  hidden); rejects with the first line that breaks a rule. Writes nothing. */
export function skillsFormFolders(lines: string[]): Promise<Folder[]> {
  return commands.skillsFormFolders(lines);
}

/** Writes the skill (its secrets are names); answers the `SKILL.md` to open. */
export function skillsCreate(form: CheckDraft): Promise<Created> {
  return commands.skillsCreate(form);
}

export async function skillsSetEnabled(
  scope: string,
  dir: string,
  name: string,
  on: boolean,
): Promise<void> {
  await commands.skillsSetEnabled(scope, dir, name, on);
}

/** Moves the skill's folder to the trash. */
export async function skillsDelete(dir: string): Promise<void> {
  await commands.skillsDelete(dir);
}

/** Shows a listed skill's folder, or its `SKILL.md`, in the file manager. Rust finds it in its own
 *  scan by (scope, dir): a global or Writer skill works, no other path does. */
export async function skillsReveal(scope: string, dir: string, file: boolean): Promise<void> {
  await commands.skillsReveal(scope, dir, file);
}

/** A `.claude/skills` skill to `.agents/skills`; answers the new folder. */
export function skillsMoveToAgents(dir: string): Promise<string> {
  return commands.skillsMoveToAgents(dir);
}

/** The `.claude/skills` copy of a skill of `.agents/skills` to the trash, while the two are
 *  separate folders; answers how they related (`same` or `differs`). */
export function skillsRemoveClaudeCopy(dir: string): Promise<wire.TwinRelation> {
  return commands.skillsRemoveClaudeCopy(dir);
}

/** The names of the secrets stored and granted to Agent. */
export function skillsSecretNames(chatId: string | null = null): Promise<string[]> {
  return commands.skillsSecretNames(chatId);
}

/** What the card of a pending skill write or run shows, in full; only for the chat it is in. */
export function skillsReviewGet(id: string, chatId: string | null): Promise<Preview> {
  return commands.skillsReviewGet(id, chatId);
}

/** The user's answer on a card: Approve lets the agent's retried call through. It carries no
 *  value: a secret the card names is typed in the entry window (`skillsOpenSecretEntry`).
 *  `recorded`: the approval was remembered (the native dialog confirmed it); `told`: the chat's
 *  agent heard the answer. */
export async function skillsReviewAnswer(answer: ReviewAnswer): Promise<ReviewAnswered> {
  return await commands.skillsReviewAnswer(answer);
}

/** "Save…" on a secret a review card names: opens the entry window for the chat's project. Each
 *  prompt counts against the chat's limits; the value is typed in that window, never here. */
export async function skillsOpenSecretEntry(
  reviewId: string,
  name: string,
  chatId: string | null,
): Promise<void> {
  await commands.skillsOpenSecretEntry(reviewId, name, chatId);
}

/** "Save…" in the New skill form: the same window, granted to the agent in every project. */
export async function skillsFormSecretEntry(name: string): Promise<void> {
  await commands.skillsFormSecretEntry(name);
}

/** The skills allowed to run their scripts without a card ("Always allow"), for this vault. */
export function skillsAllowances(): Promise<Allowance[]> {
  return commands.skillsAllowances();
}

/** Revokes one: the skill asks again on its next run. */
export async function skillsAllowanceRevoke(key: string): Promise<void> {
  await commands.skillsAllowanceRevoke(key);
}

/** What waits for the user in `.claude/skills`: the links turning on would replace, the folders
 *  left as they are, and the skills not linked. */
export function skillsClaudeFolderPlan(): Promise<ClaudeFolderPending> {
  return commands.skillsClaudeFolderPlan();
}

/** Brings `.claude/skills` to what the setting says (call it right after writing the setting).
 *  `confirmed`: the folders (labels as the plan gave them) the user agreed to replace; any other
 *  link stays and is named. Reaches every open vault. */
export function skillsClaudeFolderApply(confirmed: string[]): Promise<ClaudeFolderPending> {
  return commands.skillsClaudeFolderApply(confirmed);
}
