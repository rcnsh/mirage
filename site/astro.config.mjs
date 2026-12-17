import { defineConfig } from "astro/config";
import { fileURLToPath } from "node:url";
import { writeMarkdown } from "./agents/markdown.mjs";

const site = "https://mirag.ing";

export default defineConfig({
  site,
  // Pages are fetched when a link is hovered, so the horizon transition rarely waits on the network.
  prefetch: { prefetchAll: true, defaultStrategy: "hover" },
  // src/lib/facts.ts reads the repo's own docs (FINDINGS.md, the README, docs/, the app README) above site/.
  vite: { server: { fs: { allow: [".."] } } },
  integrations: [
    {
      // A Markdown copy of every built page, which the Worker serves to agents (agents/markdown.mjs).
      name: "mirage-markdown",
      hooks: {
        "astro:build:done": async ({ dir, logger }) => {
          const written = await writeMarkdown(fileURLToPath(dir), site);
          logger.info(`Markdown copies: ${written.join(", ")}`);
        },
      },
    },
  ],
});
