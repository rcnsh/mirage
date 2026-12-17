// The site's Worker: the static assets in dist/, with content negotiation in front of them. A
// request whose Accept header prefers text/markdown to text/html gets a page's Markdown copy
// (written by agents/markdown.mjs at build time) instead of its HTML, and a missing page answers
// 404 with Markdown. Every page response says `Vary: Accept`, so a cache keeps the two apart.
// Anything that isn't a page (fonts, images, sitemap, llms.txt) passes through untouched.

const MARKDOWN = "text/markdown; charset=utf-8";

/** The q-value an Accept header gives `type` (`text/markdown`), by its most specific matching range. */
export function quality(accept, type) {
  const [major] = type.split("/");
  let best = { specificity: -1, q: 0 };
  for (const part of (accept || "").split(",")) {
    const [range, ...params] = part.trim().toLowerCase().split(";");
    const r = range.trim();
    const specificity = r === type ? 2 : r === `${major}/*` ? 1 : r === "*/*" ? 0 : -1;
    if (specificity <= best.specificity) continue;
    const qParam = params.map((p) => p.trim()).find((p) => p.startsWith("q="));
    const q = qParam ? Number.parseFloat(qParam.slice(2)) : 1;
    best = { specificity, q: Number.isFinite(q) ? q : 0 };
  }
  return best.q;
}

/** Whether a request asks for Markdown: it names text/markdown and rates it at least as high as HTML. */
export function wantsMarkdown(accept) {
  if (!/text\/markdown/i.test(accept || "")) return false;
  const md = quality(accept, "text/markdown");
  return md > 0 && md >= quality(accept, "text/html");
}

/** Where a page's Markdown copy is, given its path: `/` → `/index.md`, `/method/` → `/method.md`. */
export function markdownPath(pathname) {
  const path = pathname.replace(/index\.html$/, "").replace(/\.html$/, "/");
  if (path === "/") return "/index.md";
  return `${path.replace(/\/+$/, "")}.md`;
}

function withHeaders(response, headers) {
  const out = new Response(response.body, response);
  for (const [k, v] of Object.entries(headers)) out.headers.set(k, v);
  return out;
}

const varyAccept = (response) => {
  const vary = response.headers.get("Vary");
  if (vary && /(^|,)\s*accept\s*(,|$)/i.test(vary)) return response;
  return withHeaders(response, { Vary: vary ? `${vary}, Accept` : "Accept" });
};

const CONDITIONAL = ["If-None-Match", "If-Modified-Since", "If-Match", "If-Unmodified-Since", "If-Range"];

/** The request without its validators, so what a page is gets decided on the page itself. */
function unconditional(request) {
  const headers = new Headers(request.headers);
  for (const h of CONDITIONAL) headers.delete(h);
  return new Request(request, { headers });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    const markdown = wantsMarkdown(request.headers.get("Accept"));
    // The HTML's validators never answer for the Markdown (a client may hold the HTML's ETag), so
    // a Markdown request looks at the page unconditionally and revalidates against the copy.
    const response = await env.ASSETS.fetch(markdown ? unconditional(request) : request);
    // The site's own Markdown files say what they are, however they're asked for.
    if (url.pathname.endsWith(".md") && response.ok) return withHeaders(response, { "Content-Type": MARKDOWN });
    const page = (response.headers.get("Content-Type") || "").startsWith("text/html");
    if (!page) return response;
    if (!markdown) return varyAccept(response);

    const found = response.status !== 404;
    const target = new URL(found ? markdownPath(url.pathname) : "/404.md", url);
    const md = await env.ASSETS.fetch(
      new Request(target, { method: request.method === "HEAD" ? "HEAD" : "GET", headers: found ? request.headers : {} }),
    );
    // A page with no Markdown copy keeps its HTML rather than failing.
    if (!md.ok && md.status !== 304) return varyAccept(response);
    const out = new Response(request.method === "HEAD" || md.status === 304 ? null : md.body, {
      status: found ? md.status : 404,
      headers: md.headers,
    });
    out.headers.set("Content-Type", MARKDOWN);
    out.headers.set("Vary", "Accept");
    if (!out.headers.has("Cache-Control")) out.headers.set("Cache-Control", response.headers.get("Cache-Control") || "public, max-age=0, must-revalidate");
    return out;
  },
};
