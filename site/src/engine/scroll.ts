// Native scrolling, published as one feed (position, speed, progress) for the header and the water.
// There is no smooth-scroll library: the page scrolls exactly as the browser does.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";

gsap.registerPlugin(ScrollTrigger);

export type ScrollState = { y: number; velocity: number; progress: number };
const state: ScrollState = { y: 0, velocity: 0, progress: 0 };
const listeners = new Set<(s: ScrollState) => void>();
let started = false;
let locked = false;

export function initScroll() {
  if (started) return;
  started = true;
  addEventListener("scroll", native, { passive: true });
}

function native() {
  const max = document.documentElement.scrollHeight - innerHeight;
  state.velocity = scrollY - state.y;
  state.y = scrollY;
  state.progress = max > 0 ? scrollY / max : 0;
  listeners.forEach((fn) => fn(state));
}

export const onScroll = (fn: (s: ScrollState) => void) => {
  listeners.add(fn);
  return () => listeners.delete(fn);
};
/** Holds the page still (the open menu, a transition) without moving it. */
export const stopScroll = () => {
  if (locked) return;
  locked = true;
  document.documentElement.style.overflow = "hidden";
};
export const startScroll = () => {
  if (!locked) return;
  locked = false;
  document.documentElement.style.overflow = "";
};
export function resetScroll() {
  scrollTo(0, 0);
  state.y = 0;
  state.velocity = 0;
}
