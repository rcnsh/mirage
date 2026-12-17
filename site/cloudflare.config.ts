import { bindings, defineConfig } from "cf/config";

// `astro build` writes dist/ (with a Markdown copy of each page); scripts/output.mjs puts it and
// worker/index.js into Build Output, and `cf deploy --prebuilt` uploads that (`npm run deploy`).
// The Worker runs before the assets so it can answer `Accept: text/markdown` with Markdown. No
// other bindings, and no secrets.
export default defineConfig({
  worker: {
    name: "mirage-site",
    compatibilityDate: "2026-12-01",
    entrypoint: "./worker/index.js",
    env: { ASSETS: bindings.assets() },
    domains: ["mirag.ing"],
    workersDev: false,
    previewUrls: false,
    assets: { notFoundHandling: "404-page", runWorkerFirst: true },
  },
});
