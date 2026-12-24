import { useEffect, useMemo, useState } from "react";
import { indexProperties } from "../ipc";
import { propertyChoices } from "../lib/property-choices";
import type { BaseDocument, VaultProperty } from "../lib/types";
import { errorMessage } from "@/lib/error-message";
import { FIELD } from "./toolbar-menu";
import { Dropdown } from "@/components/dropdown/dropdown";

/** Vault properties from the index, fetched when a menu that needs them opens. */
export function useVaultProperties(): { properties: VaultProperty[]; error: string | null } {
  const [state, setState] = useState<{ properties: VaultProperty[]; error: string | null }>({
    properties: [],
    error: null,
  });
  useEffect(() => {
    let live = true;
    indexProperties().then(
      (properties) => live && setState({ properties, error: null }),
      (e) => live && setState({ properties: [], error: errorMessage(e) }),
    );
    return () => {
      live = false;
    };
  }, []);
  return state;
}

interface Props {
  value: string;
  document: Pick<BaseDocument, "formulas" | "properties">;
  vault: readonly VaultProperty[];
  /** Ids to leave out (already used). */
  exclude?: ReadonlySet<string>;
  /** Text of the empty option (`""`); no empty option when omitted. */
  none?: string;
  label: string;
  onChange: (id: string) => void;
}

/** A dropdown of property ids; the current value stays selectable even when unknown. */
export function PropertySelect({ value, document, vault, exclude, none, label, onChange }: Props) {
  const choices = useMemo(() => {
    const all = propertyChoices(vault, document).filter(
      (c) => !exclude?.has(c.id) || c.id === value,
    );
    if (value !== "" && !all.some((c) => c.id === value)) all.unshift({ id: value, label: value });
    return all;
  }, [vault, document, exclude, value]);
  return (
    <Dropdown
      ariaLabel={label}
      value={value}
      pinned={none !== undefined ? [{ value: "", label: none }] : undefined}
      options={choices.map((c) => ({ value: c.id, label: c.label }))}
      onChange={onChange}
      className={FIELD}
    />
  );
}
