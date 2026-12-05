import type { MouseEvent } from "react";
import { useFileStats } from "@/hooks/use-tabs";
import { FeaturePane } from "@/components/feature-pane";
import { useBooleanSetting, useSetSetting } from "@/hooks/use-settings";
import { useRegistryItems } from "@/hooks/use-registry-items";
import { FeatureDivider } from "@/components/feature-divider";
import { byOrder } from "@/lib/features/order";
import { withFeatureDivider } from "@/lib/features/origin";
import { statusItemContributions } from "@/lib/features/status-items";
import {
  FOOTER_METRICS,
  showFooterContextMenu,
  type FooterMetricSettingKey,
} from "./footer-context-menu";
import { menuPointFromEvent } from "./editor-context-menu";

function FooterMetric({ label, value }: { label: string; value: number }) {
  return (
    <div className="flex items-center gap-1.5">
      <span className="text-[var(--text-muted)]">{value.toLocaleString()}</span>
      <span>{label}</span>
    </div>
  );
}

export function DocumentFooter({ filePath }: { filePath: string }) {
  const stats = useFileStats(filePath);
  const setSetting = useSetSetting();
  const visibility: Record<FooterMetricSettingKey, boolean> = {
    "statusbar.show-words": useBooleanSetting("statusbar.show-words"),
    "statusbar.show-characters": useBooleanSetting("statusbar.show-characters"),
    "statusbar.show-paragraphs": useBooleanSetting("statusbar.show-paragraphs"),
  };
  const visibleMetrics = FOOTER_METRICS.filter((metric) => visibility[metric.settingKey]);
  // Items features add (`contributes.statusItems`), after the counts.
  const statusItems = byOrder(useRegistryItems(statusItemContributions));

  if (visibleMetrics.length === 0 && statusItems.length === 0) return null;

  const handleContextMenu = (event: MouseEvent<HTMLDivElement>) => {
    event.preventDefault();
    void showFooterContextMenu(
      {
        visibility,
        onToggle: (key, visible) => {
          void setSetting(key, visible);
        },
      },
      menuPointFromEvent(event),
    );
  };

  return (
    <div
      data-document-footer
      onContextMenu={handleContextMenu}
      className="flex absolute bottom-0 w-full z-10 h-11 shrink-0 items-center justify-end gap-5 px-6 text-[13px] leading-[1.15] text-[var(--text-muted)] md:px-8"
    >
      {withFeatureDivider(
        visibleMetrics.map((metric) => (
          <FooterMetric
            key={metric.settingKey}
            label={metric.footerLabel}
            value={stats[metric.statKey]}
          />
        )),
        statusItems.map((item) => (
          <FeaturePane key={item.id} contribution={item} filePath={filePath} />
        )),
        <FeatureDivider key="feature-divider" />,
      )}
    </div>
  );
}
