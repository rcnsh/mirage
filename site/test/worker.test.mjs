// The Worker's content negotiation and redirects, against a stand-in for the assets binding.
import { test } from "node:test";
import assert from "node:assert/strict";
import worker, { markdownPath, movedTo, quality, wantsMarkdown } from "../worker/index.js";

test("quality takes the most specific range", () => {
  assert.equal(quality("text/markdown", "text/markdown"), 1);
  assert.equal(quality("text/html;q=0.9, */*;q=0.1", "text/markdown"), 0.1);
  assert.equal(quality("text/*;q=0.5, text/markdown;q=0.8", "text/markdown"), 0.8);
  assert.equal(quality("text/markdown;q=0", "text/markdown"), 0);
  assert.equal(quality("", "text/html"), 0);
});

test("Markdown only when asked for by name and rated at least as high as HTML", () => {
  assert.ok(wantsMarkdown("text/markdown"));
  assert.ok(wantsMarkdown("text/markdown, text/html;q=0.9, */*;q=0.8"));
  assert.ok(wantsMarkdown("text/markdown, */*"));
  assert.ok(!wantsMarkdown("text/html;q=1, text/markdown;q=0.5"));
  assert.ok(!wantsMarkdown("text/markdown;q=0"));
  // What browsers send.
  assert.ok(!wantsMarkdown("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"));
  assert.ok(!wantsMarkdown("*/*"));
  assert.ok(!wantsMarkdown(null));
});

test("markdownPath names each page's copy", () => {
  assert.equal(markdownPath("/"), "/index.md");
  assert.equal(markdownPath("/index.html"), "/index.md");
  assert.equal(markdownPath("/findings/"), "/findings.md");
  assert.equal(markdownPath("/findings"), "/findings.md");
  assert.equal(markdownPath("/findings/index.html"), "/findings.md");
  assert.equal(markdownPath("/404.html"), "/404.md");
});

// A stand-in for the assets binding: pages as HTML, Markdown copies, a font, and the 404 page.
const files = {
  "/": ["text/html", "<h1>home</h1>"],
  "/findings/": ["text/html", "<h1>findings</h1>"],
  "/index.md": ["text/markdown", "# home"],
  "/findings.md": ["text/markdown", "# findings"],
  "/404.md": ["text/markdown", "# Not found"],
  "/nomd/": ["text/html", "<h1>no copy</h1>"],
  "/fonts/a.woff2": ["font/woff2", "font"],
};
const env = {
  ASSETS: {
    fetch: async (input) => {
      const { pathname } = new URL(input.url ?? input);
      const file = files[pathname];
      // Each file's ETag is its path, and a request holding it is answered 304 with no Content-Type,
      // as the assets are.
      const etag = `"${pathname}"`;
      if (file && input.headers?.get("If-None-Match") === etag) return new Response(null, { status: 304, headers: { ETag: etag } });
      if (file) return new Response(file[1], { headers: { "Content-Type": file[0], ETag: etag } });
      return new Response("<h1>Not found</h1>", { status: 404, headers: { "Content-Type": "text/html" } });
    },
  },
};
const get = (path, accept, method = "GET", headers = {}) =>
  worker.fetch(new Request(`https://mirag.ing${path}`, { method, headers: { ...(accept ? { Accept: accept } : {}), ...headers } }), env);

test("each form revalidates against its own ETag", async () => {
  // A client holding the HTML's ETag that asks for Markdown gets the Markdown, not a 304.
  const crossed = await get("/findings/", "text/markdown", "GET", { "If-None-Match": '"/findings/"' });
  assert.equal(crossed.status, 200);
  assert.equal(await crossed.text(), "# findings");
  assert.equal(crossed.headers.get("ETag"), '"/findings.md"');
  // Holding the Markdown's own ETag, it is a 304 that still says what it varies on.
  const fresh = await get("/findings/", "text/markdown", "GET", { "If-None-Match": '"/findings.md"' });
  assert.equal(fresh.status, 304);
  assert.equal(fresh.headers.get("Vary"), "Accept");
  // HTML revalidates as before.
  const html = await get("/findings/", "text/html", "GET", { "If-None-Match": '"/findings/"' });
  assert.equal(html.status, 304);
});

test("a page asked for as Markdown is its Markdown copy, with Vary: Accept", async () => {
  const r = await get("/", "text/markdown");
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  assert.equal(r.headers.get("Vary"), "Accept");
  assert.equal(await r.text(), "# home");
  assert.equal(await (await get("/findings/", "text/markdown")).text(), "# findings");
});

test("a browser still gets HTML, with Vary: Accept", async () => {
  const r = await get("/", "text/html,application/xhtml+xml,*/*;q=0.8");
  assert.equal(r.headers.get("Content-Type"), "text/html");
  assert.equal(r.headers.get("Vary"), "Accept");
  assert.equal(await r.text(), "<h1>home</h1>");
});

test("a missing page asked for as Markdown is a 404 with a Markdown body", async () => {
  const r = await get("/nope", "text/markdown");
  assert.equal(r.status, 404);
  assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  assert.equal(r.headers.get("Vary"), "Accept");
  assert.equal(await r.text(), "# Not found");
  const html = await get("/nope", "text/html");
  assert.equal(html.status, 404);
  assert.equal(html.headers.get("Content-Type"), "text/html");
});

test("HEAD gets the Markdown headers and no body", async () => {
  const r = await get("/", "text/markdown", "HEAD");
  assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8");
  assert.equal(await r.text(), "");
});

test("a page with no Markdown copy keeps its HTML", async () => {
  const r = await get("/nomd/", "text/markdown");
  assert.equal(r.status, 200);
  assert.equal(r.headers.get("Content-Type"), "text/html");
  assert.equal(r.headers.get("Vary"), "Accept");
});

test("assets that aren't pages pass through untouched", async () => {
  const r = await get("/fonts/a.woff2", "text/markdown");
  assert.equal(r.headers.get("Content-Type"), "font/woff2");
  assert.equal(r.headers.get("Vary"), null);
});

test("a .md file says it is Markdown", async () => {
  const r = await get("/findings.md");
  assert.equal(r.headers.get("Content-Type"), "text/markdown; charset=utf-8");
});

test("validators still answer for what isn't a page, however it's asked for", async () => {
  for (const path of ["/fonts/a.woff2", "/findings.md"]) {
    const r = await get(path, "text/markdown, */*", "GET", { "If-None-Match": `"${path}"` });
    assert.equal(r.status, 304, path);
  }
});

test("a browser's 304 for a page still says Vary: Accept", async () => {
  const r = await get("/findings/", "text/html", "GET", { "If-None-Match": '"/findings/"' });
  assert.equal(r.status, 304);
  assert.equal(r.headers.get("Vary"), "Accept");
});

test("pages that moved to the docs answer a 301 there, as HTML or Markdown", async () => {
  const moved = {
    "/method/": "https://docs.mirag.ing/",
    "/method": "https://docs.mirag.ing/",
    "/method.md": "https://docs.mirag.ing/",
    "/method/index.html": "https://docs.mirag.ing/",
    "/environments/": "https://docs.mirag.ing/shipped-environments",
    "/environments.md": "https://docs.mirag.ing/shipped-environments",
    "/gateway/": "https://docs.mirag.ing/gateway",
    "/gateway.md": "https://docs.mirag.ing/gateway",
  };
  for (const [path, to] of Object.entries(moved)) {
    for (const accept of ["text/html", "text/markdown"]) {
      const r = await get(path, accept);
      assert.equal(r.status, 301, `${path} ${accept}`);
      assert.equal(r.headers.get("Location"), to, path);
    }
  }
});

test("only the moved pages redirect", () => {
  for (const path of ["/", "/findings/", "/start/", "/gateway-x/", "/method/x", "/constructor", "/__proto__"]) assert.equal(movedTo(path), undefined, path);
});
