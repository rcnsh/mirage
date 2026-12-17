// Declarative motion through data attributes:
//   data-split="lines|words"   masked text rises into place (SplitText), on scroll or with the intro
//   data-reveal="up|fade|clip|mirror"
//                               a block rises, fades, is uncovered upward from its baseline (clip),
//                               or downward from its top edge (mirror: a reflection under a clip)
//   data-intro                  plays with the page's intro instead of on scroll
//   data-delay="0.2"            extra delay, in seconds
// Nothing here runs under reduced motion, and the CSS keeps content visible without JS.
import { gsap } from "gsap";
import { ScrollTrigger } from "gsap/ScrollTrigger";
import { SplitText } from "gsap/SplitText";
import { ease, prefersReducedMotion } from "./env";

gsap.registerPlugin(ScrollTrigger, SplitText);

const durations = { lines: 0.9, words: 0.85 } as const;
const staggers = { lines: 0.08, words: 0.03 } as const;

// autoSplit splits again after a font load or resize; a text that already rose stays up.
function splitTween(el: HTMLElement, isIntro: boolean) {
  const type = (el.dataset.split === "words" ? "words" : "lines") as keyof typeof durations;
  const delay = parseFloat(el.dataset.delay || "0");
  const s = { tween: undefined as gsap.core.Tween | undefined, done: false, requested: false };
  SplitText.create(el, {
    type: type === "lines" ? "lines" : "lines,words",
    mask: "lines",
    autoSplit: true,
    linesClass: "split-line",
    onSplit(self) {
      gsap.set(el, { visibility: "visible" });
      if (s.done) return;
      s.tween = gsap.from(type === "lines" ? self.lines : self.words, {
        yPercent: 110,
        duration: durations[type],
        stagger: staggers[type],
        ease: ease.out,
        delay,
        paused: isIntro && !s.requested,
        onComplete: () => {
          s.done = true;
        },
        scrollTrigger: isIntro ? undefined : { trigger: el, start: "top 90%", once: true },
      });
      return s.tween;
    },
  });
  return () => {
    s.requested = true;
    s.tween?.play();
  };
}

function blockTween(el: HTMLElement, paused: boolean) {
  const kind = el.dataset.reveal || "up";
  const delay = parseFloat(el.dataset.delay || "0");
  const clipped = kind === "clip" || kind === "mirror";
  const from: gsap.TweenVars =
    kind === "fade"
      ? { autoAlpha: 0 }
      : kind === "clip"
        ? { clipPath: "inset(100% 0% 0% 0%)", autoAlpha: 1 }
        : kind === "mirror"
          ? { clipPath: "inset(0% 0% 100% 0%)", autoAlpha: 1 }
          : { y: 36, autoAlpha: 0 };
  const to: gsap.TweenVars = clipped ? { clipPath: "inset(0% 0% 0% 0%)" } : {};
  gsap.set(el, { visibility: "visible" });
  return gsap.fromTo(el, from, {
    ...to,
    y: 0,
    autoAlpha: 1,
    duration: kind === "fade" ? 0.7 : 0.95,
    ease: ease.out,
    delay,
    paused,
    // GSAP reads a clearProps key even when it is undefined: only set it when it means something.
    ...(clipped ? { clearProps: "clipPath" } : {}),
    scrollTrigger: paused ? undefined : { trigger: el, start: "top 92%", once: true },
  });
}

/** Wires every reveal in `root` and returns the page's intro timeline, paused. */
export function initReveals(root: ParentNode = document) {
  const intro = gsap.timeline({ paused: true });
  if (prefersReducedMotion()) return intro;
  root.querySelectorAll<HTMLElement>("[data-split]").forEach((el) => {
    const isIntro = el.hasAttribute("data-intro");
    const play = splitTween(el, isIntro);
    if (isIntro) intro.add(play, 0);
  });
  root.querySelectorAll<HTMLElement>("[data-reveal]").forEach((el) => {
    const isIntro = el.hasAttribute("data-intro");
    const t = blockTween(el, isIntro);
    if (isIntro) intro.add(() => void t.play(), 0);
  });
  return intro;
}
