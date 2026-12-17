// Assembles cf's Build Output (.cloudflare/output/v1) from the built site: dist/ as the assets and
// worker/index.js as the Worker in front of them, for `cf deploy --prebuilt`. cf can't build this
// itself without turning the Astro site into a server-rendered one through its adapter; the Worker
// is one dependency-free module, so it needs no bundler either. The Worker's settings are in
// cloudflare.config.ts, which this reads, so there is one copy of them.

import { cp, mkdir, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import config from "../cloudflare.config.ts";

const site = join(dirname(fileURLToPath(import.meta.url)), "..");
const root = join(site, ".cloudflare/output/v1");
const worker = join(root, "workers/default");

const { entrypoint, ...settings } = config.worker;

await rm(join(site, ".cloudflare/output"), { recursive: true, force: true });
await mkdir(join(worker, "bundle"), { recursive: true });
await cp(join(site, "dist"), join(worker, "assets"), { recursive: true });
await cp(join(site, entrypoint), join(worker, "bundle/index.js"));
await writeFile(join(root, "config.json"), JSON.stringify({ producer: { name: "mirage-site", version: "1" }, buildContext: { isPreview: false } }));
await writeFile(
  join(worker, "worker.config.json"),
  JSON.stringify({ ...settings, manifest: { type: "complete", mainModule: "index.js", modules: { "index.js": { type: "esm" } } } }, null, 2),
);
console.log(`Build Output written to ${root}`);
