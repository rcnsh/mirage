// Page transitions. The adapter runs leave() while the next page loads, so a transition adds
// little or no wait.
import { gsap } from "gsap";
import { horizon } from "../motion/horizon";
import { prefersReducedMotion } from "./env";

export type Transition = {
  leave: () => Promise<unknown> | gsap.core.Animation;
  enter: () => Promise<unknown> | gsap.core.Animation;
};

// The page's content: the header stays put across a navigation.
const content = () => document.querySelectorAll("#main, body > footer");

const reduced: Transition = {
  leave: () => gsap.to(content(), { autoAlpha: 0, duration: 0.15 }),
  enter: () => gsap.fromTo(content(), { autoAlpha: 0 }, { autoAlpha: 1, duration: 0.2, clearProps: "opacity,visibility" }),
};

const pick = () => (prefersReducedMotion() ? reduced : horizon);

export const playLeave = () => Promise.resolve(pick().leave());
export const playEnter = () => Promise.resolve(pick().enter());
