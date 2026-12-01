import { HugeiconsIcon } from "@hugeicons/react";
import { Loading03Icon } from "@hugeicons/core-free-icons";

/** The one spinner: it becomes a static "…" under prefers-reduced-motion (agent spec 3.7). */
export function Spinner({ size = 13 }: { size?: number }) {
  return (
    <span aria-hidden="true" className="inline-flex items-center text-text-icon-muted">
      <span className="motion-safe:inline motion-reduce:hidden">
        <HugeiconsIcon
          icon={Loading03Icon}
          size={size}
          strokeWidth={1.75}
          className="animate-spin"
          aria-hidden="true"
        />
      </span>
      <span className="hidden motion-reduce:inline">…</span>
    </span>
  );
}
