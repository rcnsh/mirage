// The Astro adapter (ClientRouter). The leave animation runs alongside fetching the next page.
import { boot, cleanup, enter, leave, syncFlags } from "./index";

let swapped = false;
let back = false;

export function start(setup: () => void) {
  document.addEventListener("astro:before-preparation", (e) => {
    back = e.navigationType === "traverse";
    if (back) return;
    const load = e.loader;
    e.loader = async () => {
      await Promise.all([leave(), load()]);
    };
  });
  document.addEventListener("astro:before-swap", () => cleanup());
  document.addEventListener("astro:after-swap", () => {
    swapped = true;
    syncFlags();
  });
  document.addEventListener("astro:page-load", () => {
    // The first page's own load event, which can come after a link on it was already followed.
    if (!swapped) return;
    swapped = false;
    enter(!back);
  });
  boot(setup);
}
