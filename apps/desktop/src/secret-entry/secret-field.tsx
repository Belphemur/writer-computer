import type { ComponentProps } from "react";

/** The one password field of the window: a secret's value, or the password of an export. What is
 *  typed in it is never echoed. `onPasted` runs once a paste has landed. */
export function SecretField({
  label,
  value,
  onType,
  onEnter,
  onPasted,
  ...input
}: {
  label: string;
  value: string;
  onType: (value: string) => void;
  onEnter: () => void;
  onPasted?: () => void;
} & Pick<ComponentProps<"input">, "ref"> & { [data: `data-${string}`]: string | boolean }) {
  return (
    <label>
      {label}
      <input
        {...input}
        type="password"
        value={value}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => onType(e.target.value)}
        onPaste={() => {
          // let the paste land first, then empty what it came from
          if (onPasted) window.setTimeout(onPasted, 0);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            onEnter();
          }
        }}
      />
    </label>
  );
}
