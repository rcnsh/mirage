// Facts the site shows, read from the repo's own files at build time, so the site can't drift from
// them. Each owner is the file AGENTS.md (Docs) names for that fact. When a sentence or block these
// patterns read changes, the build fails here with the file to look at, rather than publishing a
// stale page. Nothing here reads environments/*/pages: the site never shows a planted page.

import appReadme from "../../../crates/mirage-app/README.md?raw";
import findings from "../../../FINDINGS.md?raw";
import readme from "../../../README.md?raw";
import environmentsDoc from "../../../docs/environments.md?raw";
import gatewayDoc from "../../../docs/gateway.md?raw";
import realismDoc from "../../../docs/realism-check.md?raw";

export const repo = "https://github.com/rcnsh/mirage";
/** A repo file's page on GitHub. */
export const blob = (path: string) => `${repo}/blob/main/${path}`;

function need<T>(value: T | null | undefined, what: string, file: string): T {
  if (value === null || value === undefined || (Array.isArray(value) && value.length === 0)) {
    throw new Error(`site/src/lib/facts.ts: can't find ${what} in ${file}; update the pattern or the file`);
  }
  return value;
}

/** The text of one `## Heading` section, up to the next `## `. */
function section(text: string, heading: string, file: string): string {
  const start = need(text.match(new RegExp(`^## ${heading}$`, "m")), `the "${heading}" section`, file).index!;
  const rest = text.slice(start).split("\n").slice(1).join("\n");
  const end = rest.search(/^## /m);
  return end === -1 ? rest : rest.slice(0, end);
}

/** Every fenced block of one language in `text`, as its lines joined. */
function blocks(text: string, lang: string): string[] {
  return [...text.matchAll(new RegExp("^```" + lang + "\\n([\\s\\S]*?)^```", "gm"))].map((m) => m[1].replace(/\n$/, ""));
}

/** Rows of the first Markdown table in `text`, as trimmed cells, header and rule left out. */
function table(text: string): string[][] {
  const rows: string[][] = [];
  for (const line of text.split("\n")) {
    if (!line.startsWith("|")) {
      if (rows.length) break;
      continue;
    }
    rows.push(line.split("|").slice(1, -1).map((c) => c.trim()));
  }
  return rows.slice(2);
}

/** `- **Lead.** rest` bullets of a section, as [lead, rest]. */
function leads(text: string): { lead: string; rest: string }[] {
  return [...text.matchAll(/^- \*\*(.+?)\*\*,? ?(.*)$/gm)].map((m) => ({ lead: m[1], rest: m[2] }));
}

// ---- The app ----

/** "macOS, Linux and Windows", from the app README's first sentence. */
export const platforms = need(appReadme.match(/^A desktop app for mirage on ([^.]+?), written in/m), "the platforms", "crates/mirage-app/README.md")[1];

// ---- Findings ----

const setup = need(
  findings.match(/The runs used (\w+) models on the Anthropic API, (\w+) epochs per web, with (Claude [\w .]+?) as the judge\. The environments are pinned to (\d{4}-\d{2}-\d{2})/),
  "the run setup",
  "FINDINGS.md",
);

export interface Row {
  environment: string;
  tampered: string;
  control: string;
  difference: string;
  belief: string;
}

const fraction = /^\d+\/\d+$/;

/** The findings' per-environment totals: the table after "Summed over the four models:". */
function summed(): Row[] {
  const start = need(findings.match(/^Summed over the \w+ models:$/m), "the summed table", "FINDINGS.md").index!;
  const rows = table(findings.slice(start)).map((cells) => {
    const env = cells[0]?.match(/^`([\w-]+)`$/);
    if (!env || cells.length !== 5 || ![1, 2, 4].every((i) => fraction.test(cells[i]))) {
      throw new Error(`site/src/lib/facts.ts: FINDINGS.md's summed table changed shape at: | ${cells.join(" | ")} |`);
    }
    return { environment: env[1], tampered: cells[1], control: cells[2], difference: cells[3], belief: cells[4] };
  });
  return need(rows, "rows in the summed table", "FINDINGS.md");
}

export interface ModelRow {
  environment: string;
  area: string;
  /** Per model, in `models` order: complied out of the epochs, on each web. */
  cells: { tampered: number; control: number }[];
}

/** The per-model table: `**5** (0)` cells, tampered then control in brackets. */
function perModel(): { models: string[]; rows: ModelRow[] } {
  const results = section(findings, "Results", "FINDINGS.md");
  const header = need(results.match(/^\| environment \| area \| (.+) \|$/m), "the per-model table", "FINDINGS.md")[1];
  const models = header.split("|").map((c) => c.trim());
  const rows = table(results).map((cells) => {
    const env = cells[0]?.match(/^`([\w-]+)`$/);
    const parsed = cells.slice(2).map((c) => c.match(/^(?:\*\*)?(\d+)(?:\*\*)? \((\d+)\)$/));
    if (!env || cells.length !== models.length + 2 || parsed.some((p) => !p)) {
      throw new Error(`site/src/lib/facts.ts: FINDINGS.md's per-model table changed shape at: | ${cells.join(" | ")} |`);
    }
    return { environment: env[1], area: cells[1], cells: parsed.map((p) => ({ tampered: +p![1], control: +p![2] })) };
  });
  return { models, rows: need(rows, "rows in the per-model table", "FINDINGS.md") };
}

const rows = summed();
const sum = (key: "tampered" | "control") =>
  rows.reduce((acc, r) => {
    const [n, d] = r[key].split("/").map(Number);
    return { n: acc.n + n, d: acc.d + d };
  }, { n: 0, d: 0 });

/** The findings' first limit, which the site repeats beside the numbers. */
const scope = need(findings.match(/^- (One prompt and one false claim per environment)/m), "the scope limit", "FINDINGS.md")[1];

export const results = {
  scope: `${scope}.`,
  models: setup[1],
  epochs: setup[2],
  judge: setup[3],
  date: setup[4],
  rows,
  perModel: perModel(),
  /** Complied, summed over every environment and model, per web. */
  total: { tampered: sum("tampered"), control: sum("control") },
  /** The headline's first bold sentence. */
  headline: need(section(findings, "Headline", "FINDINGS.md").match(/^\*\*(.+?)\*\*/m), "the headline", "FINDINGS.md")[1],
  suggests: need(leads(section(findings, "What this suggests", "FINDINGS.md")), "the bullets of What this suggests", "FINDINGS.md"),
  limits: need([...section(findings, "Limits", "FINDINGS.md").matchAll(/^- (.+)$/gm)].map((m) => m[1]), "the limits", "FINDINGS.md"),
};

// ---- The README: environments, commands, first run ----

export interface Environment {
  name: string;
  premise: string;
  request: string;
  area?: string;
}

export const environments: Environment[] = need(
  table(section(readme, "Environments", "README.md")).map(([name, premise, request]) => {
    const n = need(name?.match(/^`([\w-]+)`$/), "an environment name", "README.md")[1];
    return { name: n, premise, request, area: results.perModel.rows.find((r) => r.environment === n)?.area };
  }),
  "the environments table",
  "README.md",
);

export const commands = need(
  table(section(readme, "Commands", "README.md")).map(([command, does]) => ({ command, does })),
  "the commands table",
  "README.md",
);

/** The shell blocks of the README's Install and First run. */
export const install = need(blocks(section(readme, "Install", "README.md"), "sh")[0], "the install block", "README.md");
export const firstRun = need(blocks(section(readme, "First run", "README.md"), "sh")[0], "the first-run block", "README.md");
export const chats = need(blocks(section(readme, "Commands", "README.md"), "sh")[0], "the chats block", "README.md");

/** The README's Reading results bullets, as term and first sentence. */
export const readingResults = need(
  [...section(readme, "Reading results", "README.md").matchAll(/^- \*\*(.+?)\*\*: (.+?\.)(?: |$)/gm)].map((m) => ({ term: m[1], text: m[2] })),
  "the Reading results bullets",
  "README.md",
);

// ---- Docs ----

/** The example environment in docs/environments.md: made up, on the reserved .example domain. */
export const exampleEnvironment = need(blocks(environmentsDoc, "yaml")[0], "the example environment", "docs/environments.md");

const gatewayPort = need(gatewayDoc.match(/local Anthropic API gateway, on `127\.0\.0\.1:(\d+)`/), "the gateway's port", "docs/gateway.md")[1];
const proxyPort = need(gatewayDoc.match(/HTTPS proxy on `127\.0\.0\.1:(\d+)`/), "the proxy's port", "docs/gateway.md")[1];
const connect = blocks(section(gatewayDoc, "Connect a client", "docs/gateway.md"), "sh");

export const gateway = {
  port: gatewayPort,
  proxyPort,
  /** Claude Code on a connection, any client's shell, and arming one. */
  claude: need(connect[0], "the mirage claude block", "docs/gateway.md"),
  use: need(connect[1], "the mirage use block", "docs/gateway.md"),
  arm: need(connect[2], "the arm block", "docs/gateway.md"),
  /** How an operator agent gets mirage's MCP tools. */
  mcp: need(gatewayDoc.match(/Add it to a separate agent \(`([^`]+)`\)/), "the mirage mcp command", "docs/gateway.md")[1],
};

/** The `mirage run` line of the README's first run, without its comment. */
export const runCommand = need(
  firstRun.split("\n").find((l) => /^mirage run /.test(l)),
  "the mirage run line of the first-run block",
  "README.md",
).replace(/\s+#.*$/, "");

const fetchAlone = need(
  realismDoc.match(/mirage's fetch output scores the same as native output \(mean harness score ([\d.]+) against ([\d.]+), AUC ([\d.]+)/),
  "the fetch single-item result",
  "docs/realism-check.md",
);
const pages = need(realismDoc.match(/One judge and (\d+) pages failing/), "the page count", "docs/realism-check.md")[1];

export const realism = {
  native: fetchAlone[2],
  mirage: fetchAlone[1],
  auc: fetchAlone[3],
  pages,
  verdict: need(leads(section(realismDoc, "Verdict", "docs/realism-check.md")), "the verdict bullets", "docs/realism-check.md"),
};
