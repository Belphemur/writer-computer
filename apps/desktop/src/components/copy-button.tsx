import { useLayoutEffect, useRef } from "react";
import { createCodeCopyButton } from "@/lib/code-copy-button";

/** The shared copy button (`lib/code-copy-button.ts`) for React: copies `text`, with a check for a
 *  moment. A new `text` starts with no check. */
export function CopyButton({
  text,
  label,
  className = "",
}: {
  text: string;
  label: string;
  className?: string;
}) {
  const slot = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    slot.current?.replaceChildren(createCodeCopyButton(() => text, undefined, label));
  }, [text, label]);
  return <span ref={slot} className={`inline-flex align-middle ${className}`} />;
}
