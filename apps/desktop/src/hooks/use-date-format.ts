import { useMemo } from "react";
import { useSetting } from "@/hooks/use-settings";
import type { DateFormatOptions } from "@/lib/stored-date";
import { useSettingsStore } from "@/stores/settings-store";

/** The display date format settings (`appearance.date-format` and its custom pattern) as the one
 *  options object the date formatters take. Subscribing to both re-renders the surface when the
 *  setting changes. */
export function useDateFormat(): DateFormatOptions {
  const dateFormat = useSetting("appearance.date-format");
  const pattern = useSetting("appearance.date-format-custom");
  return useMemo(() => ({ dateFormat, pattern }), [dateFormat, pattern]);
}

/** The same options as they are now, outside a component. */
export function currentDateFormat(): DateFormatOptions {
  const { settings } = useSettingsStore.getState();
  return {
    dateFormat: settings["appearance.date-format"] as string | undefined,
    pattern: settings["appearance.date-format-custom"] as string | undefined,
  };
}
