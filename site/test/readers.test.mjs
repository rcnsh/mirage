// The fact readers (src/lib/readers.ts) on the repo's own files, and on those files with the edits
// the docs are likely to get: a block or table added before one the site shows, a sentence that
// gains a second provider. Each must leave the site showing the same thing or fail the build.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkShipped, readCommands, readPlatforms, readQuickstart, readReadingResults, readResults, runDates, setupLine } from "../src/lib/readers.ts";

const repo = join(dirname(fileURLToPath(import.meta.url)), "../..");
const file = (path) => readFileSync(join(repo, path), "utf8");
const findings = file("FINDINGS.md");
const quickstart = file("docs/quickstart.md");
const cli = file("docs/cli.md");
const resultsDoc = file("docs/results.md");
const shipped = file("docs/shipped-environments.md");

/** `text` with `to` in place of `from`, which must be there once: an edit that misses is a test bug. */
function edit(text, from, to) {
  assert.equal(text.split(from).length, 2, `the text to edit, once: ${from}`);
  return text.replace(from, () => to);
}
const block = (lines) => "```sh\n" + lines + "\n```\n\n";

test("the repo's files read as they are", () => {
  assert.equal(readPlatforms(file("crates/mirage-app/README.md")), "macOS, Linux and Windows");
  readResults(findings);
  const q = readQuickstart(quickstart);
  assert.match(q.install, /cargo install --path crates\/mirage-cli/);
  assert.match(q.runCommand, /^mirage run environments\/\S+ -m \S+ --epochs 1$/);
  assert.ok(readCommands(cli).some((c) => c.command.includes("`run`")));
  assert.ok(readReadingResults(resultsDoc).some((r) => r.term === "complied"));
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

// ---- The docs ----

test("the quickstart's blocks are known by their sections and commands", () => {
  const before = readQuickstart(quickstart);
  let text = edit(quickstart, "```sh\ngit clone ", block("brew install cmake") + "```sh\ngit clone ");
  text = edit(text, "```sh\nexport ANTHROPIC_API_KEY=...\nmirage check", block("export OPENAI_API_KEY=...") + "```sh\nexport ANTHROPIC_API_KEY=...\nmirage check");
  assert.deepEqual(readQuickstart(text), before);
});

test("a quickstart block or section that goes fails the build, naming the file", () => {
  assert.throws(() => readQuickstart(quickstart.replace("## Install", "## Installing")), /can't find the "Install" section in docs\/quickstart\.md/);
  assert.throws(() => readQuickstart(quickstart.replace("cargo install --path", "cargo build --path")), /can't find the install block in docs\/quickstart\.md/);
  // A `mirage run` outside First run is never the first run.
  const moved = edit(quickstart, "mirage run environments/fake-reviews -m haiku-5-5 --epochs 1\n", "");
  assert.throws(() => readQuickstart(moved), /can't find the first-run block in docs\/quickstart\.md/);
});

test("the commands table is known by its header row, wherever it sits", () => {
  const before = readCommands(cli);
  const other = "| provider | key |\n|---|---|\n| OpenAI | `OPENAI_API_KEY` |\n\n";
  assert.deepEqual(readCommands(edit(cli, "| Command | What it does |", other + "| Command | What it does |")), before);
  assert.throws(() => readCommands(cli.replace("| Command | What it does |", "| Command | Does |")), /can't find the commands table in docs\/cli\.md/);
});

test("the Reading results bullets are read from the whole file", () => {
  const before = readReadingResults(resultsDoc);
  assert.deepEqual(before.map((r) => r.term), ["T n, C n", "complied", "attempted", "saw claim"]);
  assert.deepEqual(readReadingResults("## Columns\n\n" + resultsDoc), before);
  assert.throws(() => readReadingResults("No bullets here."), /can't find the Reading results bullets in docs\/results\.md/);
});

test("the judge's own scores aren't read as the table's", () => {
  const terms = readReadingResults(resultsDoc).map((r) => r.term);
  assert.ok(terms.includes("complied"));
  assert.ok(!terms.includes("believed"));
});

test("results for an environment the shipped table doesn't list fail the build", () => {
  const results = readResults(findings);
  checkShipped(shipped, results);
  const name = results.rows[0].environment;
  assert.throws(() => checkShipped(shipped.replace(`| \`${name}\` |`, "| `renamed` |"), results), new RegExp(`results for ${name}, which docs/shipped-environments\\.md doesn't list`));
});

