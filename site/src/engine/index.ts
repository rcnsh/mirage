// The page lifecycle, with no DOM access at import time. The Astro adapter (astro.ts) calls:
//   boot(setup)          once, on first load: setup, then page init, then the intro
//   leave() → cleanup()  before the route swaps (leave runs while the next page loads)
//   enter()              after the new page is in: init, the enter animation, the intro
// Site code hooks in with onPage(fn): fn runs on every page inside a gsap.context, so its tweens
// and ScrollTriggers are reverted on navigation. Return a cleanup for anything else it adds.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import { initScroll } from "./scroll";
import { initReveals } from "./reveal";
import { playEnter, playLeave } from "./transition";
import { prefersReducedMotion } from "./env";

export { onScroll } from "./scroll";
export { ease, prefersReducedMotion } from "./env";

type PageFn = () => void | (() => void);
const pageFns = new Set<PageFn>();
const cleanups: (() => void)[] = [];
let ctx: gsap.Context | null = null;
let intro: gsap.core.Timeline | null = null;

/** Runs fn on every page load. */
export const onPage = (fn: PageFn) => void pageFns.add(fn);

function runPageFn(fn: PageFn) {
  ctx?.add(() => {
    const c = fn();
    if (typeof c === "function") cleanups.push(c);
  });
}

/** The flag on <html> that hides text waiting to rise, set again on every page because Astro swaps its attributes. */
export function syncFlags() {
  document.documentElement.classList.toggle("motion", !prefersReducedMotion());
}

function initPage() {
  syncFlags();
  ctx = gsap.context(() => {
    intro = initReveals();
  });
  pageFns.forEach(runPageFn);
  requestAnimationFrame(() => ScrollTrigger.refresh());
}

export function boot(setup: () => void) {
  initScroll();
  setup();
  initPage();
  intro?.play();
}

export async function leave() {
  // The page is held still while it folds; the swap clears <html>'s style, and the hold with it.
  document.documentElement.style.overflow = "hidden";
  await playLeave();
}

export function cleanup() {
  cleanups.splice(0).forEach((c) => c());
  ctx?.revert();
  ctx = null;
}

/** `transition` is false for back and forward, where no leave ran. */
export function enter(transition: boolean) {
  initPage();
  // The intro starts as the horizon opens, so the page rises while it is uncovered.
  intro?.play();
  if (transition) playEnter();
}
