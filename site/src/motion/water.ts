// Every [data-water] block on a page (the home wordmark, an inner page's word) gets its live
// reflection. The water is the one thing that moves at rest; scrolling stirs it, and it settles on
// its own. The pointer leaves it alone.
import { gsap } from "gsap";
import { ease, onPage, onScroll, prefersReducedMotion } from "../engine";
import { mountReflection, type Reflection } from "../scripts/reflection";

export function startWater() {
  const live = new Set<Reflection>();
  addEventListener("mirage:settled", () => live.forEach((r) => r.refresh()));
  // After a page switch the new reflection arrives disturbed and settles; the first load is calm.
  let arrivals = 0;
  // A restored scroll position after a swap is a jump, not a scroll: don't stir for it.
  let calmUntil = 0;
  document.addEventListener("astro:after-swap", () => (calmUntil = performance.now() + 400));
  onScroll(({ velocity }) => {
    if (performance.now() < calmUntil) return;
    const amount = Math.min(1, Math.abs(velocity) / 40);
    if (amount > 0.02) live.forEach((r) => r.stir(amount));
  });

  onPage(() => {
    let gone = false;
    const arrived = arrivals++ > 0;
    const off: (() => void)[] = [];
    document.querySelectorAll<HTMLElement>("[data-water]").forEach((block) => {
      const word = block.querySelector<HTMLElement>("[data-word]");
      const horizon = block.querySelector<HTMLElement>("[data-horizon]");
      const host = block.querySelector<HTMLElement>("[data-reflection]");
      if (!word || !horizon || !host) return;
      if (!prefersReducedMotion()) gsap.from(host, { autoAlpha: 0, duration: 1.6, delay: 0.35, ease: ease.out });
      mountReflection(word, horizon, host)
        .then((r) => {
          if (!r) return;
          if (gone) return r.destroy();
          live.add(r);
          if (arrived && !prefersReducedMotion()) r.stir(1);
          // Mounted mid-unfold, it measured a scaled page; the settled event measures it again.
          if (arrived) r.refresh();
          off.push(() => {
            live.delete(r);
            r.destroy();
          });
        })
        .catch(() => host.classList.remove("live"));
    });
    return () => {
      gone = true;
      off.splice(0).forEach((f) => f());
    };
  });
}
