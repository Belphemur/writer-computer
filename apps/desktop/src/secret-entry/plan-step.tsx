import type { ReactNode } from "react";
import type { EntryFormProps, ImportPlan } from "./client";
import { EntryFrame, type useWork } from "./entry-frame";

/** What was typed or ticked before, and the focus in it, goes away when the preview comes. */
const focusWhenShown = (el: HTMLElement | null) => el?.focus();

/** The second step of an import, here or on a server: what it would do, by name, then the import.
 *  When the secrets changed since, the new plan is shown in its place and nothing was written. */
export function PlanStep({
  client,
  info,
  onCancel,
  work,
  plan,
  onPlan,
  title,
  action,
  says,
  textOf,
}: EntryFormProps & {
  work: ReturnType<typeof useWork>;
  plan: ImportPlan;
  onPlan: (plan: ImportPlan) => void;
  title: ReactNode;
  /** The confirming button, and what it says meanwhile. */
  action: string;
  says: string;
  textOf: (e: unknown) => string;
}) {
  async function run() {
    const changed = await client.import();
    if (!changed) return;
    onPlan(changed);
    work.setProblem("The secrets changed. Check the list.");
  }

  const parts = [
    ["Replaces", plan.replaced],
    ["Adds", plan.added],
    ["Skipped", plan.skipped],
  ] as const;
  const notes = [
    plan.added.length > 0 &&
      (info.server ? "New secrets work in every project." : "New secrets start with no access."),
    plan.skipped.length > 0 && "The agent cannot use the skipped ones.",
  ].filter(Boolean);
  return (
    <EntryFrame
      title={title}
      work={work}
      action={action}
      ready={plan.added.length + plan.replaced.length > 0}
      onAction={() => void work.run(says, run, textOf)}
      onCancel={onCancel}
    >
      <div className="names" tabIndex={0} ref={focusWhenShown}>
        {parts.map(
          ([does, names]) =>
            names.length > 0 && (
              <section key={does} data-entry-plan={does}>
                <h2>
                  {does} {names.length}
                </h2>
                <ul>
                  {names.map((name) => (
                    <li key={name}>
                      <code>{name}</code>
                    </li>
                  ))}
                </ul>
              </section>
            ),
        )}
      </div>
      <ServerNote info={info} />
      {notes.length > 0 && <p className="note">{notes.join(" ")}</p>}
    </EntryFrame>
  );
}

/** Which server the secrets go to, in every step that leads there. */
export function ServerNote({ info }: Pick<EntryFormProps, "info">) {
  return (
    info.server && (
      <p className="note" data-entry-where>
        Stored on {info.server} ({info.serverAddress}), for its agent.
      </p>
    )
  );
}
