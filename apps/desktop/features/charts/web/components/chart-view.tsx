import type { ChartLocation } from "@/components/editor-area/page-kinds/chart";
import type { PageViewProps } from "@/lib/features/slots";
import { Chart } from "./chart";

/** The chart tab (page kind `chart`, slot `page-view:chart`). */
export function ChartView({ location, isActive }: PageViewProps<ChartLocation>) {
  return (
    <div data-pane data-testid="chart-view" className="h-full">
      <Chart path={location.path} isActive={isActive} />
    </div>
  );
}
