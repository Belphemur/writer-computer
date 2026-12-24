/** The look of a chart's own controls: text until it is pointed at. */
export const quietButton =
  "shrink-0 rounded-md px-2 py-0.5 hover:bg-[var(--item-hover-bg)] hover:text-[var(--text-primary)]";

export function Retry({ onClick }: { onClick: () => void }) {
  return (
    <button type="button" className={quietButton} onClick={onClick}>
      Retry
    </button>
  );
}
