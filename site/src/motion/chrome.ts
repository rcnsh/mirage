// The parts every page shares: the header that steps aside while you read down and comes back
// when you scroll up, the phone menu, and the copy buttons on code blocks.
import { gsap } from "gsap";
import { ease, onPage, onScroll, prefersReducedMotion, startScroll, stopScroll } from "../engine";

export function startChrome() {
  let last = 0;
  onScroll(({ y }) => {
    const h = document.documentElement.classList;
    h.toggle("scrolled", y > 8);
    if (Math.abs(y - last) < 6) return;
    h.toggle("frame-away", y > 240 && y > last && !h.contains("menu-open"));
    last = y;
  });
  // Astro swaps <html>'s attributes on navigation: start the new page with the header shown.
  document.addEventListener("astro:after-swap", () => {
    document.documentElement.classList.remove("frame-away", "scrolled", "menu-open");
    last = 0;
  });
  // Back and forward restore the scroll position after the swap: start from there, so the jump
  // doesn't read as scrolling down and send the header away.
  document.addEventListener("astro:page-load", () => {
    last = scrollY;
    document.documentElement.classList.toggle("scrolled", scrollY > 8);
  });

  onPage(() => menu());
  onPage(() => copyButtons());
}

function menu() {
  const root = document.querySelector<HTMLElement>("[data-menu]");
  const opener = document.querySelector<HTMLButtonElement>("[data-menu-open]");
  const closer = root?.querySelector<HTMLButtonElement>("[data-menu-close]");
  if (!root || !opener || !closer) return;
  const words = () => root.querySelectorAll(".menu__word");
  const focusables = () => [...root.querySelectorAll<HTMLElement>("a[href], button")];

  const open = () => {
    // A close still running would hide this menu when it ends; a reduced-motion open has no tween
    // to clear the clip that close left behind.
    gsap.killTweensOf(root);
    gsap.set(root, { clearProps: "clipPath" });
    root.hidden = false;
    opener.setAttribute("aria-expanded", "true");
    document.documentElement.classList.add("menu-open");
    stopScroll();
    if (!prefersReducedMotion()) {
      gsap.fromTo(root, { clipPath: "inset(0 0 100% 0)" }, { clipPath: "inset(0 0 0% 0)", duration: 0.7, ease: ease.inOut });
      gsap.fromTo(words(), { yPercent: 110 }, { yPercent: 0, duration: 0.9, ease: ease.out, stagger: 0.05, delay: 0.25 });
    }
    focusables()[1]?.focus();
  };
  const close = (restore = true) => {
    if (root.hidden) return;
    opener.setAttribute("aria-expanded", "false");
    document.documentElement.classList.remove("menu-open");
    const done = () => {
      root.hidden = true;
      startScroll();
      if (restore) opener.focus();
    };
    if (prefersReducedMotion()) return done();
    gsap.to(root, { clipPath: "inset(0 0 100% 0)", duration: 0.55, ease: ease.inOut, onComplete: done });
  };
  const key = (e: KeyboardEvent) => {
    if (root.hidden) return;
    if (e.key === "Escape") return close();
    if (e.key !== "Tab") return;
    const list = focusables();
    const first = list[0];
    const lastEl = list[list.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      lastEl.focus();
    } else if (!e.shiftKey && document.activeElement === lastEl) {
      e.preventDefault();
      first.focus();
    }
  };
  const onOpen = () => open();
  const onClose = () => close();
  // A link in the menu starts a navigation: hide the menu now, so the page fades out from under it.
  const onLink = (e: Event) => {
    if ((e.target as HTMLElement).closest("a")) {
      gsap.killTweensOf(root);
      root.hidden = true;
      opener.setAttribute("aria-expanded", "false");
      document.documentElement.classList.remove("menu-open");
      startScroll();
    }
  };
  opener.addEventListener("click", onOpen);
  closer.addEventListener("click", onClose);
  root.addEventListener("click", onLink);
  document.addEventListener("keydown", key);
  return () => {
    opener.removeEventListener("click", onOpen);
    closer.removeEventListener("click", onClose);
    root.removeEventListener("click", onLink);
    document.removeEventListener("keydown", key);
  };
}

function copyButtons() {
  const off: (() => void)[] = [];
  document.querySelectorAll<HTMLElement>("[data-code]").forEach((block) => {
    const button = block.querySelector<HTMLButtonElement>("[data-copy]");
    const code = block.querySelector("code");
    if (!button || !code) return;
    let timer = 0;
    const copy = async () => {
      try {
        await navigator.clipboard.writeText(code.textContent ?? "");
        button.textContent = "Copied";
        button.dataset.copied = "";
      } catch {
        button.textContent = "Select and copy";
      }
      clearTimeout(timer);
      timer = window.setTimeout(() => {
        button.textContent = "Copy";
        delete button.dataset.copied;
      }, 1800);
    };
    button.addEventListener("click", copy);
    off.push(() => {
      clearTimeout(timer);
      button.removeEventListener("click", copy);
    });
  });
  return () => off.forEach((f) => f());
}
