import { useState } from "react";
import { sentSecretsErrorText } from "@/lib/secrets-client";
import type { EntryFormProps, ImportPlan } from "./client";
import { EntryFrame, messageOf, useWork } from "./entry-frame";
import { NameChoice, useNameChoice } from "./name-choice";
import { PlanStep, ServerNote } from "./plan-step";

const textOf = messageOf("Writer could not send the secrets.", sentSecretsErrorText);
const TITLE = "Send secrets";

/** Chosen secrets to a paired server (ADR 2026-12-31, section 4): the names, then what the server
 *  says it would do, then the send. Rust encrypts them with a password of its own for each send. */
export function SendForm(props: EntryFormProps) {
  const { client, info, onCancel } = props;
  const [plan, setPlan] = useState<ImportPlan | null>(null);
  const choice = useNameChoice(info);
  const work = useWork();

  if (plan) {
    const step = { ...props, work, plan, onPlan: setPlan, textOf };
    return <PlanStep {...step} title={TITLE} action="Send" says="Sending…" />;
  }

  const ask = async () => setPlan(await client.previewSend(choice.chosen));
  return (
    <EntryFrame
      title={TITLE}
      work={work}
      action="Continue"
      ready={choice.chosen.length > 0}
      onAction={() => void work.run("Checking…", ask, textOf)}
      onCancel={onCancel}
    >
      {info.names.length > 0 ? (
        <NameChoice {...choice} />
      ) : (
        <p className="note">No secret here is one an agent can use.</p>
      )}
      <ServerNote info={info} />
    </EntryFrame>
  );
}
