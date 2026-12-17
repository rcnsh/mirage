// Each built page as Markdown, for agents: the Worker (worker/index.js) serves it to a request that
// asks for text/markdown, and it is public at the page's own path plus `.md` (`/method.md`; the home
// page is `/index.md`). The Markdown is made from the built HTML, so a page's content has one source.

import { readdir, readFile, writeFile } from "node:fs/promises";
import { join, relative } from "node:path";
import TurndownService from "turndown";
import { tables } from "turndown-plugin-gfm";
// The Worker finds a page's Markdown by the same rule that names it here.
import { markdownPath } from "../worker/index.js";

export { markdownPath };

const attr = (html, pattern) => {
  const m = html.match(pattern);
  return m ? decode(m[1]) : "";
};
const decode = (s) =>
  s.replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");

function converter(page) {
  const td = new TurndownService({ headingStyle: "atx", codeBlockStyle: "fenced", bulletListMarker: "-", emDelimiter: "*" });
  td.use(tables);
  // What a reader of the page doesn't read: decoration, the copy buttons, the skip link.
  td.remove(["script", "style", "svg", "button", "template", "noscript"]);
  // Links and images point at the site, so they work wherever the Markdown is read.
  td.addRule("absolute-links", {
    filter: (node) => node.nodeName === "A" && node.getAttribute("href"),
    replacement: (content, node) => {
      // A link made of separate parts (the home index's word and line) keeps them apart.
      const parts = [...node.childNodes].filter((n) => n.nodeType === 1 || n.textContent.trim());
      const joined = parts.length > 1 && parts.every((n) => n.nodeType === 1 && n.nodeName !== "CODE");
      const text = (joined ? parts.map((n) => td.escape(n.textContent.trim())).filter(Boolean).join(": ") : content)
        .replace(/\s+/g, " ")
        .trim();
      const href = new URL(node.getAttribute("href"), page).href;
      return text ? `[${text}](${href})` : "";
    },
  });
  td.addRule("absolute-images", {
    filter: "img",
    replacement: (_, node) => {
      const src = node.getAttribute("src");
      return src ? `![${(node.getAttribute("alt") || "").replace(/\s+/g, " ")}](${new URL(src, page).href})` : "";
    },
  });
  // A figure's caption reads as its own paragraph.
  td.addRule("figcaption", { filter: "figcaption", replacement: (content) => `\n\n${content.trim()}\n\n` });
  // The document's title is its one `#` heading, so the page's own headings sit a level below it.
  td.addRule("headings", {
    filter: ["h1", "h2", "h3", "h4", "h5", "h6"],
    replacement: (content, node) => `\n\n${"#".repeat(Math.min(Number(node.nodeName[1]) + 1, 6))} ${content.replace(/\s+/g, " ").trim()}\n\n`,
  });
  // A definition list keeps each term beside its definition.
  td.addRule("dt", { filter: "dt", replacement: (content) => `\n\n**${content.trim()}**: ` });
  td.addRule("dd", { filter: "dd", replacement: (content) => `${content.trim()}\n\n` });
  // Added last, so it is checked before every other rule: what is hidden from readers (decoration,
  // the skip link) goes, whatever element carries it.
  td.addRule("hidden", {
    filter: (node) => node.getAttribute?.("aria-hidden") === "true" || node.classList?.contains("skip"),
    replacement: () => "",
  });
  return td;
}

/**
 * One built page as Markdown: its title, its description, the text of its `<main>`, and where to
 * find the rest. `page` is the page's absolute URL; `site` the site's root.
 */
export function pageMarkdown(html, page, site) {
  const title = attr(html, /<title>([^<]*)<\/title>/);
  const description = attr(html, /<meta name="description" content="([^"]*)"/);
  const main = html.match(/<main\b[^>]*>([\s\S]*)<\/main>/);
  if (!main) throw new Error(`site/agents/markdown.mjs: ${page} has no <main>`);
  const body = converter(page)
    .turndown(main[1])
    // Break hints for narrow screens (in long environment names) mean nothing in Markdown.
    .replace(/​/g, "")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
  const index = new URL("/llms.txt", site).href;
  const sitemap = new URL("/sitemap.xml", site).href;
  return [`# ${title}`, description && `> ${description}`, body, `---\n\nAll pages: [llms.txt](${index}) · [sitemap](${sitemap})`]
    .filter(Boolean)
    .join("\n\n")
    .concat("\n");
}

async function* htmlFiles(dir) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) yield* htmlFiles(path);
    else if (entry.name.endsWith(".html")) yield path;
  }
}

/** Writes a `.md` beside every built page in `dist` (the 404 page's is `/404.md`). Returns the paths written. */
export async function writeMarkdown(dist, site) {
  const written = [];
  for await (const file of htmlFiles(dist)) {
    const pathname = `/${relative(dist, file).split("\\").join("/")}`;
    const page = new URL(pathname.replace(/index\.html$/, "").replace(/404\.html$/, "404"), site).href;
    const out = markdownPath(pathname);
    await writeFile(join(dist, out), pageMarkdown(await readFile(file, "utf8"), page, site));
    written.push(out);
  }
  return written.sort();
}
