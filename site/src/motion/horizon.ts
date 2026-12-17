// The page transition, from the site's one image: a word and its reflection meeting at a line.
//
// Leaving, the page folds toward the horizon: everything above the line sinks to it and everything
// below rises to it, as a reflection does when the water goes still, and fades as it goes. The
// next page unfolds from its own horizon, its word rising off the line, and its reflection arrives
// stirred and settles (motion/water.ts). The header never moves. No overlay, nothing full-screen.
import { gsap } from "gsap";
import { ease, setTransition } from "../engine";

const main = () => document.getElementById("main");
const footer = () => document.querySelector("body > footer");

/** The y the page folds about, in the main element's own box: the page's horizon when it is on
 *  screen, else the middle of the viewport. */
function origin(el: HTMLElement): string {
  const box = el.getBoundingClientRect();
  const line = document.querySelector("[data-horizon]")?.getBoundingClientRect();
  const y = line && line.top > 0 && line.top < innerHeight ? line.top : innerHeight / 2;
  return `50% ${Math.round(y - box.top)}px`;
}

export function startHorizon() {
  setTransition({
    leave: () => {
      const m = main();
      if (!m) return Promise.resolve();
      return gsap
        .timeline()
        .to(m, { transformOrigin: origin(m), scaleY: 0.78, autoAlpha: 0, duration: 0.42, ease: "power2.in" }, 0)
        .to(footer(), { autoAlpha: 0, duration: 0.3 }, 0);
    },
    enter: () => {
      const m = main();
      if (!m) return Promise.resolve();
      return gsap
        .timeline()
        .fromTo(
          m,
          { transformOrigin: origin(m), scaleY: 0.9, autoAlpha: 0 },
          {
            scaleY: 1,
            autoAlpha: 1,
            duration: 0.9,
            ease: ease.out,
            clearProps: "transform,transformOrigin,opacity,visibility",
            // The reflection measured the word while the page was still unfolding: measure again.
            onComplete: () => dispatchEvent(new Event("mirage:settled")),
          },
          0,
        )
        .fromTo(footer(), { autoAlpha: 0 }, { autoAlpha: 1, duration: 0.6, clearProps: "opacity,visibility" }, 0.2);
    },
  });
}
