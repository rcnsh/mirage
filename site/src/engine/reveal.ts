// Declarative motion through data attributes, played with the page's intro:
//   data-split                  masked lines of text rise into place (SplitText)
//   data-reveal="fade|clip|mirror"
//                               a block fades, is uncovered upward from its baseline (clip),
//                               or downward from its top edge (mirror: a reflection under a clip)
//   data-delay="0.2"            extra delay, in seconds
// Nothing here runs under reduced motion, and the CSS keeps content visible without JS.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import { SplitText } from "gsap/SplitText";
import { ease, prefersReducedMotion } from "./env";

gsap.registerPlugin(ScrollTrigger, SplitText);

const delayOf = (el: HTMLElement) => parseFloat(el.dataset.delay || "0");

// autoSplit splits again after a font load or resize; a text that already rose stays up.
function splitTween(el: HTMLElement) {
  const s = { tween: undefined as gsap.core.Tween | undefined, done: false, requested: false };
  SplitText.create(el, {
    type: "lines",
    mask: "lines",
    autoSplit: true,
    linesClass: "split-line",
    onSplit(self) {
      gsap.set(el, { visibility: "visible" });
      if (s.done) return;
      s.tween = gsap.from(self.lines, {
        yPercent: 110,
        duration: 0.9,
        stagger: 0.08,
        ease: ease.out,
        delay: delayOf(el),
        paused: !s.requested,
        onComplete: () => {
          s.done = true;
        },
      });
      return s.tween;
    },
  });
  return () => {
    s.requested = true;
    s.tween?.play();
  };
}

const from = {
  fade: { autoAlpha: 0 },
  clip: { clipPath: "inset(100% 0% 0% 0%)", autoAlpha: 1 },
  mirror: { clipPath: "inset(0% 0% 100% 0%)", autoAlpha: 1 },
};

function blockTween(el: HTMLElement) {
  const kind = el.dataset.reveal as keyof typeof from;
  gsap.set(el, { visibility: "visible" });
  return gsap.fromTo(el, from[kind], {
    autoAlpha: 1,
    duration: kind === "fade" ? 0.7 : 0.95,
    ease: ease.out,
    delay: delayOf(el),
    paused: true,
    // GSAP reads a clearProps key even when it is undefined: only set it when it means something.
    ...(kind === "fade" ? {} : { clipPath: "inset(0% 0% 0% 0%)", clearProps: "clipPath" }),
  });
}

/** Wires every reveal on the page and returns its intro timeline, paused. */
export function initReveals() {
  const intro = gsap.timeline({ paused: true });
  if (prefersReducedMotion()) return intro;
  document.querySelectorAll<HTMLElement>("[data-split]").forEach((el) => {
    intro.add(splitTween(el), 0);
  });
  document.querySelectorAll<HTMLElement>("[data-reveal]").forEach((el) => {
    const t = blockTween(el);
    intro.add(() => void t.play(), 0);
  });
  return intro;
}
