// Global motion, registered once on the client before the first page starts.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import { ease, onPage, prefersReducedMotion } from "../engine";
import { startWater } from "./water";
import { startChrome } from "./chrome";

export function setupMotion() {
  startWater();
  startChrome();
  onPage(tides);
  ripple();
}

// Bars and marks that stand on a horizon ([data-tide] holds them): the line draws first, then each
// group ([data-tide-group], a column) rises from it as the line passes under it, once, when the figure
// comes into view. Bars above the line ([data-rise]) grow upward from it and bars below ([data-sink])
// downward. A count ([data-ride]: the share of its parent's height its bar's edge sits at, negative below the
// line) is a sibling of its bar, outside the box that grows, so it travels with the bar's edge on the same
// ease rather than appearing only once the bar is whole.
const line = { duration: 0.9, ease: "power3.inOut" };
const rise = { duration: 1.05, ease: ease.soft };
const groupStart = 0.18;
const groupGap = 0.11;

function tides() {
  if (prefersReducedMotion()) return;
  document.querySelectorAll<HTMLElement>("[data-tide]").forEach((fig) => {
    const tl = gsap.timeline({ paused: true });
    tl.from(fig.querySelectorAll("[data-tide-line]"), { scaleX: 0, transformOrigin: "0% 50%", ...line }, 0);
    fig.querySelectorAll<HTMLElement>("[data-tide-group]").forEach((group, i) => {
      const at = groupStart + i * groupGap;
      // A bar grows to the height the page gave it, from its foot on the line, so its top edge
      // (an outline's border, the rounded corners) travels with it rather than being uncovered last.
      group.querySelectorAll<HTMLElement>("[data-rise], [data-sink]").forEach((bar) => {
        tl.fromTo(bar, { height: "0%" }, { height: bar.style.height, ...rise }, at);
      });
      group.querySelectorAll<HTMLElement>("[data-ride]").forEach((label) => {
        const travel = parseFloat(label.dataset.ride || "0") * (label.parentElement?.offsetHeight ?? 0);
        tl.fromTo(label, { y: travel }, { y: 0, ...rise, clearProps: "transform" }, at);
        tl.fromTo(label, { autoAlpha: 0 }, { autoAlpha: 1, duration: 0.35, ease: "power1.out" }, at + 0.05);
      });
    });
    ScrollTrigger.create({ trigger: fig, start: "top 82%", once: true, onEnter: () => void tl.play() });
  });
}

/** The CSS reflections' ripple (Base.astro's filter) stops while the reader asks for reduced motion. */
function ripple() {
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  const apply = () => {
    const animate = document.querySelector<SVGAnimateElement>("animate.motion")!;
    const svg = animate.ownerSVGElement!;
    if (still.matches) {
      animate.endElement();
      svg.pauseAnimations();
    } else {
      svg.unpauseAnimations();
      // An ended animate never begins again on its own.
      animate.beginElement();
    }
  };
  const applyStill = () => {
    if (still.matches) apply();
  };
  applyStill();
  still.addEventListener("change", apply);
  document.addEventListener("astro:after-swap", applyStill);
}
