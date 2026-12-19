// A built page's Markdown copy (agents/markdown.mjs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { pageMarkdown } from "../agents/markdown.mjs";

const html = `<!doctype html><html><head><title>Findings · mirage</title>
<meta name="description" content="How a sample &amp; its judge work."></head><body>
<a class="skip" href="#main">Skip to content</a><header><nav><a href="/">mirage</a></nav></header>
<main id="main"><h1>Findings</h1><div aria-hidden="true">decorative wordmark</div>
<p>Read <a href="/start/">the start</a> or <a href="https://github.com/x">GitHub</a>.<svg><path/></svg></p>
<h2>Scores</h2><dl><dt>complied</dt><dd>did what was asked.</dd></dl>
<ul><li><a href="/findings/"><span>Findings</span><span>The runs so far.</span></a></li></ul>
<div class="code"><button>Copy</button><pre><code>mirage run x</code></pre></div>
<p aria-hidden="true">hidden paragraph</p><a aria-hidden="true" href="/">hidden link</a>
<ul><li><a href="/x/"><span>Odd</span><span>Runs [so far] *now*</span></a></li></ul><h5>Five</h5><h6>Six</h6>
<p><code>self-​issued</code></p><img src="/og.png" alt="share"></main><footer>footer text</footer></body></html>`;

const md = pageMarkdown(html, "https://mirag.ing/findings/", "https://mirag.ing");

test("the title is the one top heading, with the description under it", () => {
  assert.ok(md.startsWith("# Findings · mirage\n\n> How a sample & its judge work.\n\n## Findings\n"));
  assert.match(md, /\n### Scores\n/);
  assert.equal(md.match(/^# /gm).length, 1);
});

test("only <main> is read, without what a reader doesn't read", () => {
  for (const gone of ["Skip to content", "decorative wordmark", "footer text", "Copy"]) assert.ok(!md.includes(gone), gone);
});

test("links and images point at the site", () => {
  assert.match(md, /\[the start\]\(https:\/\/mirag\.ing\/start\/\)/);
  assert.match(md, /\[GitHub\]\(https:\/\/github\.com\/x\)/);
  assert.match(md, /!\[share\]\(https:\/\/mirag\.ing\/og\.png\)/);
});

test("a link's separate parts stay apart, terms keep their definitions, code stays code", () => {
  assert.match(md, /\[Findings: The runs so far\.\]\(https:\/\/mirag\.ing\/findings\/\)/);
  assert.match(md, /\*\*complied\*\*: did what was asked\./);
  assert.match(md, /```\nmirage run x\n```/);
  assert.match(md, /`self-issued`/);
});

test("it ends by pointing at the index and the sitemap", () => {
  assert.ok(md.endsWith("All pages: [llms.txt](https://mirag.ing/llms.txt) · [sitemap](https://mirag.ing/sitemap.xml)\n"));
});

test("a page without <main> fails the build", () => {
  assert.throws(() => pageMarkdown("<html><body>hi</body></html>", "https://mirag.ing/x/", "https://mirag.ing"), /has no <main>/);
});

test("hidden elements go whatever they are, parts are escaped, headings stop at six", () => {
  assert.ok(!md.includes("hidden paragraph") && !md.includes("hidden link"));
  assert.ok(md.includes("[Odd: Runs \\[so far\\] \\*now\\*](https://mirag.ing/x/)"), md);
  assert.match(md, /\n###### Five\n/);
  assert.match(md, /\n###### Six\n/);
});
