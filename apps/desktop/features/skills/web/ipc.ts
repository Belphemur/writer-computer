// The typed client of the skills feature's commands (Settings > Agent > Skills and the New skill
// form). The wire types come from the generated `bindings.ts` (tauri-specta, Rust half in
// `../rust/`), so a field change in Rust is a type error here; `tests/helpers/feature-ipc.ts`
// pins every wrapper to the bindings and the manifest. The one validator is Rust's: the form asks
// `skillsCheck` and shows what it answers.
import type * as wire from "./bindings";
import { commands } from "./bindings";

export type Finding = wire.Finding;
export type FormDraft = wire.FormDraft;
export type CheckDraft = wire.CheckDraft;
export type Checked = wire.Checked;
export type SecretInput = wire.SecretInput;
export type Preview = wire.Preview;
export type ReviewAnswer = wire.ReviewAnswer;
export type Created = wire.Created;
export type Allowance = wire.Allowance;
export type DiskSkill = wire.DiskSkill;
export type SkillRow = wire.SkillRow;
export type Inventory = wire.Inventory;
export type ClaudeTwin = wire.ClaudeTwin;
export type TwinRelation = wire.TwinRelation;

/** Every skill Settings lists. */
export function skillsInventory(): Promise<Inventory> {
  return commands.skillsInventory();
}

/** What the validator says about the form as it stands, and the limits it shows; writes nothing.
 *  Takes names only: a secret's typed value never travels with the live check. */
export function skillsCheck(form: CheckDraft): Promise<Checked> {
  return commands.skillsCheck(form);
}

/** Writes the skill and stores the typed secrets; answers the `SKILL.md` to open. */
export function skillsCreate(form: FormDraft): Promise<Created> {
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
export function skillsSecretNames(): Promise<string[]> {
  return commands.skillsSecretNames();
}

/** What the card of a pending skill write or run shows, in full. */
export function skillsReviewGet(id: string): Promise<Preview> {
  return commands.skillsReviewGet(id);
}

/** The user's answer on a card: Approve stores the typed values for the secrets the card named
 *  (to the store and nowhere else) and lets the agent's retried call through. */
/** `true` when "Always allow" was recorded (the native dialog confirmed it). */
export async function skillsReviewAnswer(answer: ReviewAnswer): Promise<boolean> {
  return await commands.skillsReviewAnswer(answer);
}

/** The skills allowed to run their scripts without a card ("Always allow"), for this vault. */
export function skillsAllowances(): Promise<Allowance[]> {
  return commands.skillsAllowances();
}

/** Revokes one: the skill asks again on its next run. */
export async function skillsAllowanceRevoke(key: string): Promise<void> {
  await commands.skillsAllowanceRevoke(key);
}
