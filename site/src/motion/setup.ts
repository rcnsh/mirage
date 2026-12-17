// Global motion, registered once on the client before the first page starts.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import { ease, onPage, prefersReducedMotion } from "../engine";
import { startHorizon } from "./horizon";
import { startWater } from "./water";
import { startChrome } from "./chrome";

export function setupMotion() {
  startHorizon();
  startWater();
  startChrome();
  onPage(() => tides());
}

// Bars and marks that stand on a horizon ([data-tide] holds them): those above rise from the line,
// those below hang down from it, once, when the figure comes into view.
function tides() {
  if (prefersReducedMotion()) return;
  document.querySelectorAll<HTMLElement>("[data-tide]").forEach((fig) => {
    const up = fig.querySelectorAll("[data-rise]");
    const down = fig.querySelectorAll("[data-sink]");
    const line = fig.querySelectorAll("[data-tide-line]");
    const tl = gsap.timeline({ paused: true });
    // Only tween what the figure has, so GSAP never warns about a missing target.
    if (line.length) tl.from(line, { scaleX: 0, transformOrigin: "0% 50%", duration: 1.1, ease: ease.inOut }, 0);
    if (up.length) tl.fromTo(up, { clipPath: "inset(100% 0% 0% 0%)" }, { clipPath: "inset(0% 0% 0% 0%)", duration: 1.2, ease: ease.out, stagger: 0.07, clearProps: "clipPath" }, 0.35);
    if (down.length) tl.fromTo(down, { clipPath: "inset(0% 0% 100% 0%)" }, { clipPath: "inset(0% 0% 0% 0%)", duration: 1.2, ease: ease.out, stagger: 0.07, clearProps: "clipPath" }, 0.5);
    ScrollTrigger.create({ trigger: fig, start: "top 82%", once: true, onEnter: () => void tl.play() });
  });
}
