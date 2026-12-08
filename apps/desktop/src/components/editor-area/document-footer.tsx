import { Fragment, type MouseEvent } from "react";
import { useFileStats } from "@/hooks/use-tabs";
import { FeaturePane } from "@/components/feature-pane";
import { useSetSetting } from "@/hooks/use-settings";
import { useSettingsStore } from "@/stores/settings-store";
import { useShallow } from "zustand/react/shallow";
import { useRegistryItems } from "@/hooks/use-registry-items";
import { FeatureDivider } from "@/components/feature-divider";
import { byOrder } from "@/lib/features/order";
import { withFeatureDivider } from "@/lib/features/origin";
import { statusItemContributions } from "@/lib/features/status-items";
import { showFooterContextMenu } from "./footer-context-menu";
import { FOOTER_ITEMS, type FooterItemSettingKey } from "./footer-items";
import { menuPointFromEvent } from "./editor-context-menu";

export function DocumentFooter({ filePath }: { filePath: string }) {
  const stats = useFileStats(filePath);
  const setSetting = useSetSetting();
  // One selector over the table: an item shows unless its setting is false (the default of
  // `useBooleanSetting`), so a new entry needs no line here.
  const visibility = useSettingsStore(
    useShallow(
      (state) =>
        Object.fromEntries(
          FOOTER_ITEMS.map((item) => [item.settingKey, state.settings[item.settingKey] !== false]),
        ) as Record<FooterItemSettingKey, boolean>,
    ),
  );
  const visibleItems = FOOTER_ITEMS.filter((item) => visibility[item.settingKey]);
  // Items features add (`contributes.statusItems`), after the counts.
  const statusItems = byOrder(useRegistryItems(statusItemContributions));

  if (visibleItems.length === 0 && statusItems.length === 0) return null;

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
        visibleItems.map((item) => <Fragment key={item.settingKey}>{item.render(stats)}</Fragment>),
        statusItems.map((item) => (
          <FeaturePane key={item.id} contribution={item} filePath={filePath} />
        )),
        <FeatureDivider key="feature-divider" />,
      )}
    </div>
  );
}
