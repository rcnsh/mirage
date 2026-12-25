export const prefersReducedMotion = () => matchMedia("(prefers-reduced-motion: reduce)").matches;

// The site's one easing vocabulary. Things rise to the horizon and settle (out), the horizon
// closes and opens (inOut), small UI answers (soft).
export const ease = {
  out: "expo.out",
  inOut: "expo.inOut",
  soft: "power3.out",
} as const;
