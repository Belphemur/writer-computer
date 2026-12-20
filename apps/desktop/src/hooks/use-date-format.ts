import { useMemo } from "react";
import { useSetting } from "@/hooks/use-settings";
import type { DateFormatOptions } from "@/lib/stored-date";

/** The display date format settings (`appearance.date-format` and its custom pattern) as the one
 *  options object the date formatters take. Subscribing to both re-renders the surface when the
 *  setting changes. */
export function useDateFormat(): DateFormatOptions {
  const dateFormat = useSetting("appearance.date-format");
  const pattern = useSetting("appearance.date-format-custom");
  return useMemo(() => ({ dateFormat, pattern }), [dateFormat, pattern]);
}
