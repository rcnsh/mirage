import { defineConfig } from "cf/config";

// Static only: `astro build` writes dist/, which `cf deploy dist` uploads as
// assets. No Worker code, bindings or secrets.
export default defineConfig({
  worker: {
    name: "mirage-site",
    compatibilityDate: "2026-12-01",
    domains: ["mirag.ing"],
    workersDev: false,
    previewUrls: false,
    assets: { notFoundHandling: "404-page" },
  },
});
