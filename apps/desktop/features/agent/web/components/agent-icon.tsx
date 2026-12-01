import type { ComponentProps } from "react";
import { HugeiconsIcon } from "@hugeicons/react";

type IconSvgElement = NonNullable<ComponentProps<typeof HugeiconsIcon>["icon"]>;

export function Ico({
  icon,
  size = 14,
  className,
}: {
  icon: IconSvgElement;
  size?: number;
  className?: string;
}) {
  return (
    <HugeiconsIcon
      icon={icon}
      size={size}
      strokeWidth={1.75}
      className={className}
      aria-hidden="true"
    />
  );
}
