import { useMemo } from "react";
import { Dropdown, DROPDOWN_SETTINGS_CLASS } from "@/components/dropdown/dropdown";

interface SelectControlProps {
  value: string;
  options: string[];
  /** Display text by option value; an option without one shows its value. */
  labels?: Record<string, string>;
  onChange: (value: string) => void;
  ariaLabel: string;
  disabled?: boolean;
  className?: string;
}

/** The settings dropdown of enum, installed-font and terminal settings: the shared `Dropdown`
 *  over a list of plain values. */
export function SelectControl({
  value,
  options,
  labels,
  onChange,
  ariaLabel,
  disabled = false,
  className = "",
}: SelectControlProps) {
  const rows = useMemo(
    () => options.map((option) => ({ value: option, label: labels?.[option] ?? option })),
    [options, labels],
  );
  return (
    <Dropdown
      value={value}
      options={rows}
      onChange={onChange}
      ariaLabel={ariaLabel}
      disabled={disabled}
      className={`${DROPDOWN_SETTINGS_CLASS} ${className}`}
    />
  );
}
