// Native scrolling, published as one feed (position, speed) for the header and the water.
type ScrollState = { y: number; velocity: number };
const state: ScrollState = { y: 0, velocity: 0 };
const listeners = new Set<(s: ScrollState) => void>();

export function initScroll() {
  addEventListener("scroll", native, { passive: true });
}

function native() {
  state.velocity = scrollY - state.y;
  state.y = scrollY;
  listeners.forEach((fn) => fn(state));
}

export const onScroll = (fn: (s: ScrollState) => void) => void listeners.add(fn);
