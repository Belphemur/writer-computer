// Event and timing helpers shared by the component and editor tests (import as `@tests/helpers/events`).

/** Dispatch a bubbling, cancelable MouseEvent on `el` and return it, so a test can read
 *  `defaultPrevented`. */
export function dispatchMouse(el: Element, type: string, init: MouseEventInit = {}): MouseEvent {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, ...init });
  el.dispatchEvent(event);
  return event;
}

/** The mouse's pointer id: the one pointer jsdom (like a browser) treats as active, so a handler
 *  can `setPointerCapture` it. */
export const MOUSE_POINTER_ID = 1;

/** Dispatch a bubbling, cancelable mouse PointerEvent on `el` and return it. */
export function dispatchPointer(
  el: Element,
  type: string,
  init: PointerEventInit = {},
): PointerEvent {
  const event = new PointerEvent(type, {
    bubbles: true,
    cancelable: true,
    pointerId: MOUSE_POINTER_ID,
    pointerType: "mouse",
    ...init,
  });
  el.dispatchEvent(event);
  return event;
}

/** Let every pending promise callback and zero-delay timer run. For tests with real timers and no
 *  React `act`: under fake timers or `act`, advance them instead. */
export const flushPromises = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));
