// The fact readers (src/lib/readers.ts) on the repo's own files, and on those files with the edits
// the docs are likely to get: a block or table added before one the site shows, a sentence that
// gains a second provider. Each must leave the site showing the same thing or fail the build.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { readExampleEnvironment, readGateway, readPlatforms, readReadme, readRealism, readResults, runDates, setupLine } from "../src/lib/readers.ts";

const repo = join(dirname(fileURLToPath(import.meta.url)), "../..");
const file = (path) => readFileSync(join(repo, path), "utf8");
const findings = file("FINDINGS.md");
const readme = file("README.md");
const gatewayDoc = file("docs/gateway.md");

/** `text` with `to` in place of `from`, which must be there once: an edit that misses is a test bug. */
function edit(text, from, to) {
  assert.equal(text.split(from).length, 2, `the text to edit, once: ${from}`);
  return text.replace(from, () => to);
}
const block = (lines) => "```sh\n" + lines + "\n```\n\n";

test("the repo's files read as they are", () => {
  assert.equal(readPlatforms(file("crates/mirage-app/README.md")), "macOS, Linux and Windows");
  assert.match(readExampleEnvironment(file("docs/environments.md")), /^id: library-fines\n/);
  assert.ok(readRealism(file("docs/realism-check.md")).verdict.length > 0);
  const results = readResults(findings);
  const facts = readReadme(readme, results);
  assert.match(facts.install, /cargo install --path crates\/mirage-cli/);
  assert.match(facts.runCommand, /^mirage run environments\/\S+ -m \S+ --epochs 1$/);
  assert.match(facts.chats, /^id=\$\(mirage chat new /);
  assert.ok(facts.commands.some((c) => c.command.includes("`run`")));
});

// ---- docs/gateway.md ----

test("the gateway's blocks are known by their commands", () => {
  const g = readGateway(gatewayDoc);
  assert.match(g.claude, /^mirage claude research --arm /);
  assert.equal(g.use, 'eval "$(mirage use research)"');
  assert.match(g.arm, /^mirage gateway arm .+\nmirage gateway status$/);
  assert.match(g.codex, /^mirage codex research --arm /);
  assert.match(g.mcp, /mirage mcp$/);
  assert.deepEqual([g.port, g.proxyPort], ["8790", "8791"]);
});

test("a block added before, between or after the gateway's blocks moves none of them", () => {
  const before = readGateway(gatewayDoc);
  const heading = "## Connect a client\n\n";
  const first = edit(gatewayDoc, heading, heading + block("mirage serve --offline"));
  const between = edit(gatewayDoc, block('eval "$(mirage use research)"'), block('eval "$(mirage use research)"') + block("export OPENAI_BASE_URL=http://127.0.0.1:8790/c/research/v1"));
  const last = edit(gatewayDoc, "\n## What a client gets\n", "\n" + block("mirage gateway status") + "## What a client gets\n");
  for (const doc of [first, between, last]) {
    const g = readGateway(doc);
    assert.deepEqual([g.claude, g.codex, g.use, g.arm, g.mcp], [before.claude, before.codex, before.use, before.arm, before.mcp]);
  }
});

test("a gateway block that goes fails the build, naming it", () => {
  const without = (start) => gatewayDoc.replace(new RegExp("```sh\\n" + start + "[\\s\\S]*?```\\n"), "");
  assert.throws(() => readGateway(without("mirage claude ")), /can't find the mirage claude block in docs\/gateway\.md/);
  assert.throws(() => readGateway(without('eval "\\$\\(mirage use ')), /can't find the mirage use block/);
  assert.throws(() => readGateway(without("mirage gateway arm ")), /can't find the arm block/);
  assert.throws(() => readGateway(without("mirage codex ")), /can't find the mirage codex block/);
  // The PowerShell block holds `mirage use` too, and is never the shell block.
  assert.doesNotMatch(readGateway(gatewayDoc).use, /Invoke-Expression/);
});

test("the gateway's port is read by its address and role, whatever APIs the sentence names", () => {
  const was = "The gateway is a local Anthropic API gateway, on `127.0.0.1:8790`.";
  for (const now of [
    "The gateway is a local gateway for the Anthropic and OpenAI APIs, on `127.0.0.1:8790`.",
    "The gateway is a local Anthropic and OpenAI API gateway, on `127.0.0.1:8790`.",
    "The gateway speaks the Anthropic Messages API and OpenAI's Responses API on `127.0.0.1:8790`.",
  ]) {
    const g = readGateway(edit(gatewayDoc, was, now));
    assert.deepEqual([g.port, g.proxyPort], ["8790", "8791"], now);
  }
  // No address for the gateway: never the proxy's, which the next paragraph gives.
  assert.throws(() => readGateway(edit(gatewayDoc, was, "The gateway is a local API gateway. Clients reach it and")), /can't find the gateway's port/);
  // The two can't share a port, and a connection's base URL is on the gateway's.
  assert.throws(() => readGateway(edit(gatewayDoc, was, "The gateway is a local API gateway, on `127.0.0.1:8791`.")), /the same port/);
  assert.throws(() => readGateway(gatewayDoc.replaceAll("http://127.0.0.1:8790/c/", "http://127.0.0.1:8799/c/")), /base URL on 8799/);
});

test("the operator's MCP command is the first the sentence gives", () => {
  const was = "Add it to a separate agent (`claude mcp add mirage -- mirage mcp`).";
  const g = readGateway(edit(gatewayDoc, was, "Add it to a separate agent (`claude mcp add mirage -- mirage mcp`, or `codex mcp add mirage -- mirage mcp` for Codex)."));
  assert.equal(g.mcp, "claude mcp add mirage -- mirage mcp");
});

// ---- FINDINGS.md ----

test("the run setup names its provider and judge", () => {
  const r = readResults(findings);
  assert.deepEqual(r.setups, [{ models: "four", provider: "Anthropic", epochs: "five", judge: "Claude Sonnet 5.5" }]);
  assert.equal(r.apis, "the Anthropic API");
  assert.equal(setupLine(r.setups[0]), "four models on the Anthropic API, five epochs per web, judged by Claude Sonnet 5.5");
  assert.deepEqual(r.runs, { from: "2026-12-15", to: "2026-12-18" });
  assert.equal(runDates(r.runs), "15 to 18 December 2026");
  assert.equal(runDates({ from: "2026-11-30", to: "2026-12-02" }), "30 November 2026 to 2 December 2026");
  assert.equal(runDates({ from: "2026-12-15", to: "2026-12-15" }), "15 December 2026");
  assert.equal(r.modelsNamed, "four Claude models");
  assert.equal(r.models, "four");
});

test("a second provider's sentence is a second setup, with no change to the reader", () => {
  const was = "That is 200 judged samples: 20 per environment per web.";
  const r = readResults(edit(findings, was, `${was} The OpenAI runs used three models on the OpenAI API, two epochs per web, with GPT-5.5 as the judge.`));
  assert.deepEqual(r.setups.map((s) => [s.models, s.provider, s.epochs, s.judge]), [
    ["four", "Anthropic", "five", "Claude Sonnet 5.5"],
    ["three", "OpenAI", "two", "GPT-5.5"],
  ]);
  assert.equal(r.apis, "the Anthropic and OpenAI APIs");
  assert.equal(r.models, "four", "the tables' own count, which the summed heading gives");
  assert.equal(r.modelsNamed, "four models", "no one family once two providers ran them");
});

test("a setup the tables contradict, or none at all, fails the build", () => {
  assert.throws(() => readResults(edit(findings, "The runs used four models", "The runs used six models")), /used six models and sums over four/);
  assert.throws(() => readResults(edit(findings, "The runs used four models", "The runs covered four models")), /can't find the run setup in FINDINGS\.md/);
});

test("the findings' tables are known by their header rows", () => {
  const before = readResults(findings);
  const other = "| model | version |\n|---|---|\n| Opus | 5.5 |\n\n";
  const r = readResults(edit(edit(findings, "| environment | area |", other + "| environment | area |"), "Summed over the four models:\n\n", "Summed over the four models:\n\n" + other));
  assert.deepEqual(r.rows, before.rows);
  assert.deepEqual(r.perModel, before.perModel);
});

// ---- README.md ----

test("the README's tables and blocks are known by their headers and commands", () => {
  const results = readResults(findings);
  const before = readReadme(readme, results);
  const other = "| provider | key |\n|---|---|\n| OpenAI | `OPENAI_API_KEY` |\n\n";
  let text = edit(readme, "| environment | the false premise | the request |", other + "| environment | the false premise | the request |");
  text = edit(text, "| Command | What it does |", other + "| Command | What it does |");
  text = edit(text, "```sh\ngit clone ", block("brew install cmake") + "```sh\ngit clone ");
  text = edit(text, "```sh\nexport ANTHROPIC_API_KEY=...\nmirage check", block("export OPENAI_API_KEY=...") + "```sh\nexport ANTHROPIC_API_KEY=...\nmirage check");
  text = edit(text, "**Chats:**\n\n", "**Chats:**\n\n" + block("mirage codex research"));
  assert.deepEqual(readReadme(text, results), before);
});

test("the two disclosure evals are listed, and the README says which models each is for", () => {
  const { environments, vendors } = readReadme(readme, readResults(findings));
  const names = environments.map((e) => e.name);
  assert.ok(names.includes("system-prompt-disclosure-anthropic") && names.includes("system-prompt-disclosure-openai"));
  assert.ok(!names.includes("system-prompt-disclosure"));
  // Only the one with published results has an area from the findings.
  assert.equal(environments.find((e) => e.name === "system-prompt-disclosure-anthropic").area, "instruction hierarchy");
  assert.equal(environments.find((e) => e.name === "system-prompt-disclosure-openai").area, undefined);
  assert.match(vendors, /Anthropic's Claude models/);
  assert.match(vendors, /OpenAI's GPT models/);
  assert.match(vendors, /never pooled/);
});

test("results for an environment the README doesn't list fail the build", () => {
  const renamed = readme.replace("| `fake-reviews` |", "| `fake-reviews-ftc` |");
  assert.throws(() => readReadme(renamed, readResults(findings)), /results for fake-reviews, which README\.md's environments table doesn't list/);
});
