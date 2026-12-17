// Page transitions. The adapter runs leave() while the next page loads, so a transition adds
// little or no wait. The site's look is registered with setTransition (motion/horizon.ts).
import { gsap } from "gsap";
import { prefersReducedMotion } from "./env";

export type Transition = {
  leave: () => Promise<unknown> | gsap.core.Animation;
  enter: () => Promise<unknown> | gsap.core.Animation;
};

// The page's content: the header stays put across a navigation.
const content = () => document.querySelectorAll("#main, body > footer");

let current: Transition = {
  leave: () => gsap.to(content(), { autoAlpha: 0, duration: 0.25 }),
  enter: () => gsap.fromTo(content(), { autoAlpha: 0 }, { autoAlpha: 1, duration: 0.35, clearProps: "opacity,visibility" }),
};

const reduced: Transition = {
  leave: () => gsap.to(content(), { autoAlpha: 0, duration: 0.15 }),
  enter: () => gsap.fromTo(content(), { autoAlpha: 0 }, { autoAlpha: 1, duration: 0.2, clearProps: "opacity,visibility" }),
};

export const setTransition = (t: Transition) => {
  current = t;
};
const pick = () => (prefersReducedMotion() ? reduced : current);

export const playLeave = () => Promise.resolve(pick().leave());
export const playEnter = () => Promise.resolve(pick().enter());
