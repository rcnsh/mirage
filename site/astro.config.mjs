import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://mirag.ing",
  // Pages are fetched when a link is hovered, so the horizon transition rarely waits on the network.
  prefetch: { prefetchAll: true, defaultStrategy: "hover" },
  // src/lib/facts.ts reads the repo's own docs (FINDINGS.md, the README, docs/, the app README) above site/.
  vite: { server: { fs: { allow: [".."] } } },
});
