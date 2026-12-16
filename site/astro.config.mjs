import { defineConfig } from "astro/config";

export default defineConfig({
  site: "https://mirag.ing",
  // src/lib/facts.ts reads the repo's own docs (FINDINGS.md, the app README) above site/.
  vite: { server: { fs: { allow: [".."] } } },
});
