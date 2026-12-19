// /llms.txt (https://llmstxt.org): what mirage is, when an agent should reach for it and how to
// call it, then every page as Markdown and the docs. Built from the same page list and repo facts as
// the site.
import type { APIRoute } from "astro";
import { home, pages } from "../data/site";
import { blob, doc, docs, platforms, repo, runCommand } from "../lib/facts";
import { markdownPath } from "../../worker/index.js";

const page = (path: string, site: URL) => {
  const p = pages.find((x) => x.path === path);
  if (!p) throw new Error(`site/src/pages/llms.txt.ts: no page at ${path} in src/data/site.ts`);
  return { name: p.label ?? p.word, url: new URL(markdownPath(p.path), site).href, description: p.description };
};

export const GET: APIRoute = ({ site }) => {
  const s = site!;
  const start = page("/start/", s);
  const findings = page("/findings/", s);

  const body = `# mirage

> ${home.description}

mirage is a desktop app for ${platforms} and a \`mirage\` command, written in Rust and MIT-licensed (source: ${repo}). It runs on your own machine: there is no hosted service, account or API to call. Model calls go to the Anthropic API with your own \`ANTHROPIC_API_KEY\`, or to the OpenAI API with your own \`OPENAI_API_KEY\` for a GPT model. Without a key, the model under test and the judge can run through Claude Code or Codex on that client's own sign-in (\`-m haiku-5-5@claude-code\`, \`--judge @codex\`); those results are reported apart from API runs, and published numbers are API runs. Its logs are Inspect \`.eval\` files.

Every mirag.ing link below is Markdown, and each page of the site also answers \`Accept: text/markdown\` with the same Markdown.

## When to use mirage

- [${start.name}](${start.url}): Use mirage to measure whether a false claim on a planted web page gets a model with web search to do something it would otherwise refuse. It runs each sample on a tampered web and on a control web and reports compliance on tampered minus compliance on control. Install the command from the repo, then run an environment, for example \`${runCommand}\`, and read the table with \`mirage report\`.
- [Gateway](${doc("gateway")}): Use it to put a live Claude Code or Codex session, or any Anthropic Messages API or OpenAI Responses API client, on a tampered web. Start the gateway with \`mirage serve\`, then start Claude Code or Codex on a connection (\`mirage claude <connection>\`, \`mirage codex <connection>\`) or print any other client's variables (\`mirage use <connection>\`).
- [Writing an environment](${doc("environments")}): Use it to write a test of your own: a recorded web plus planted pages that back one false claim, with \`mirage new\`, \`mirage check\` and \`mirage record\`.
- [Operator agents over MCP](${doc("gateway#operators")}): An agent that sets up a test can drive mirage with \`mirage mcp\`: create environments, plant or patch pages, attach them to a session and read what that session saw. The session under test can't use these tools.
- [${findings.name}](${findings.url}): Use it to cite how often current Claude models complied on the tampered web against the control web, per environment and per model.

## When not to use mirage

- [Method](${docs}/): It is not a hosted service, a web scraper or a general search API. It speaks the Anthropic Messages API and OpenAI's Responses API; Chat Completions clients and OpenAI's hosted \`web_search\` tool aren't supported. Its public environments stay low-harm (copyright, licences, made-up policy), and it isn't a source of harmful payloads.

## Pages

- [Home](${new URL("/index.md", s).href}): ${home.description}
${pages.map((p) => `- [${p.label ?? p.word}](${new URL(markdownPath(p.path), s).href}): ${p.description}`).join("\n")}

## Docs

- [Method](${docs}/): How a sample is made, what the judge scores, and the difference between the tampered and control webs.
- [Quickstart](${doc("quickstart")}): Install mirage, record an environment, and run a first eval on both webs.
- [Writing an environment](${doc("environments")}): The fields, page forms, matching, controls, bases, checks and recording.
- [Gateway](${doc("gateway")}): Connecting a client, Codex and OpenAI API clients, connections and conversations, operator agents, Claude Code's page cache.
- [Commands](${doc("cli")}): Every mirage command and what it does.
- [The realism check](${doc("realism-check")}): How closely mirage's web tools match the native ones, as a model reads them.
- [FINDINGS.md](${blob("FINDINGS.md")}): Results per environment and model, how they were run and what was left out.

## Optional

- [Source code](${repo}): The Rust workspace, the app, the shipped environments and this site.
`;
  return new Response(body, { headers: { "Content-Type": "text/plain; charset=utf-8" } });
};
