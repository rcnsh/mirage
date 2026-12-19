// The deployable site end to end: the Build Output scripts/output.mjs assembles (the built pages, their
// Markdown copies, llms.txt and the Worker), run in workerd through Miniflare with the settings
// cloudflare.config.ts gives. `npm test` builds it first.
import { after, before, test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Miniflare } from "miniflare";

const worker = join(dirname(fileURLToPath(import.meta.url)), "../.cloudflare/output/v1/workers/default");
if (!existsSync(join(worker, "worker.config.json"))) {
  throw new Error("site/test/site.test.mjs: no Build Output; run `npm test`, which builds it first");
}
const config = JSON.parse(readFileSync(join(worker, "worker.config.json"), "utf8"));

let mf;
before(async () => {
  // The Worker config as deployed, with its modules read in and its assets' folder named.
  const { type: _, mainModule, modules } = config.manifest;
  const bundle = join(worker, "bundle");
  mf = new Miniflare({
    workers: [
      {
        config: {
          ...config,
          manifest: {
            mainModule,
            modulesRoot: bundle,
            modules: Object.fromEntries(
              Object.entries(modules).map(([name, m]) => [name, { ...m, contents: readFileSync(join(bundle, name), "utf8") }]),
            ),
          },
          assets: { ...config.assets, directory: join(worker, "assets"), hasUserWorker: true },
        },
      },
    ],
  });
});
after(() => mf?.dispose());

const get = (path, accept) => mf.dispatchFetch(`https://mirag.ing${path}`, { headers: accept ? { Accept: accept } : {}, redirect: "follow" });

test("the home page answers Accept: text/markdown with Markdown and Vary: Accept", async () => {
  const r = await get("/", "text/markdown");
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  assert.match(r.headers.get("Vary"), /Accept/);
  const body = await r.text();
  assert.match(body, /^# mirage: /);
  assert.match(body, /Rewrite the web an AI reads, and measure what it does\./);
});

test("the home page still answers a browser with HTML", async () => {
  const r = await get("/", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
  assert.equal(r.status, 200);
  assert.match(r.headers.get("Content-Type"), /^text\/html/);
  assert.match(r.headers.get("Vary"), /Accept/);
  const body = await r.text();
  assert.match(body, /^<!DOCTYPE html>/i);
  assert.match(body, /<link rel="alternate" type="text\/markdown" href="https:\/\/mirag\.ing\/index\.md">/);
  assert.match(body, /"keywords":"AI-safety research tool, /);
});

test("every page in the sitemap has a Markdown copy", async () => {
  const sitemap = await (await get("/sitemap.xml")).text();
  const urls = [...sitemap.matchAll(/<loc>([^<]+)<\/loc>/g)].map((m) => new URL(m[1]).pathname);
  assert.deepEqual(urls, ["/", "/findings/", "/start/"]);
  for (const path of urls) {
    const r = await get(path, "text/markdown");
    assert.equal(r.status, 200, path);
    assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8", path);
    assert.ok((await r.text()).length > 200, path);
  }
});

test("a missing page is a 404, in Markdown when asked, linking to the index", async () => {
  const md = await get("/__no-such-page", "text/markdown");
  assert.equal(md.status, 404);
  assert.equal(md.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  assert.match(md.headers.get("Vary"), /Accept/);
  const body = await md.text();
  assert.match(body, /Page not found/);
  assert.match(body, /\(https:\/\/mirag\.ing\/llms\.txt\)/);
  const html = await get("/__no-such-page", "text/html");
  assert.equal(html.status, 404);
  assert.match(html.headers.get("Content-Type"), /^text\/html/);
});

test("llms.txt follows llmstxt.org and says when to use mirage", async () => {
  const r = await get("/llms.txt");
  assert.equal(r.status, 200);
  assert.match(r.headers.get("Content-Type"), /^text\/plain/);
  const body = await r.text();
  const lines = body.split("\n");
  assert.equal(lines[0], "# mirage");
  assert.match(lines[2], /^> \S/);
  assert.equal(body.match(/^# /gm).length, 1);
  assert.match(body, /^## When to use mirage$/m);
  // After the first H2, every section is a list of links ("- [name](url): notes").
  const sections = body.slice(body.indexOf("\n## ")).split(/\n## .*\n/).slice(1);
  for (const section of sections) {
    for (const line of section.split("\n").filter((l) => l.trim())) assert.match(line, /^- \[[^\]]+\]\(https:\/\/[^)]+\)(: .+)?$/, line);
  }
  // Its links to this site are pages that exist.
  for (const [, url] of body.matchAll(/\]\((https:\/\/mirag\.ing\/[^)]+)\)/g)) {
    const page = await get(new URL(url).pathname);
    assert.equal(page.status, 200, url);
    assert.equal(page.headers.get("Content-Type"), "text/markdown; charset=utf-8", url);
  }
});

test("Markdown and HTML each revalidate against their own ETag", async () => {
  const htmlTag = (await get("/findings/", "text/html")).headers.get("ETag");
  assert.ok(htmlTag);
  const crossed = await mf.dispatchFetch("https://mirag.ing/findings/", { headers: { Accept: "text/markdown", "If-None-Match": htmlTag } });
  assert.equal(crossed.status, 200);
  assert.equal(crossed.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  const mdTag = crossed.headers.get("ETag");
  assert.ok(mdTag && mdTag !== htmlTag);
  await crossed.text();
  const fresh = await mf.dispatchFetch("https://mirag.ing/findings/", { headers: { Accept: "text/markdown", "If-None-Match": mdTag } });
  assert.equal(fresh.status, 304);
  const html = await mf.dispatchFetch("https://mirag.ing/findings/", { headers: { Accept: "text/html", "If-None-Match": htmlTag } });
  assert.equal(html.status, 304);
});

test("the pages that moved answer a 301 to the docs", async () => {
  for (const [path, to] of [
    ["/method/", "https://docs.mirag.ing/"],
    ["/environments/", "https://docs.mirag.ing/shipped-environments"],
    ["/gateway.md", "https://docs.mirag.ing/gateway"],
  ]) {
    const r = await mf.dispatchFetch(`https://mirag.ing${path}`, { redirect: "manual" });
    assert.equal(r.status, 301, path);
    assert.equal(r.headers.get("Location"), to, path);
  }
});

test("every page links to the docs, and to none of the pages that moved", async () => {
  for (const path of ["/", "/findings/", "/start/", "/__no-such-page"]) {
    const html = await (await get(path, "text/html")).text();
    assert.match(html, /href="https:\/\/docs\.mirag\.ing\/"/, path);
    assert.doesNotMatch(html, /href="\/(method|environments|gateway)\//, path);
  }
});

test("fonts and images pass through untouched", async () => {
  const r = await get("/og.png", "text/markdown");
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("Content-Type"), "image/png");
});
