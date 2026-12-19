// How the site reads its facts out of the repo's Markdown: each function takes a file's text and
// returns what the site shows, or throws naming the file, so a build never publishes a stale or
// misread page. src/lib/facts.ts gives them the real files; site/test/readers.test.mjs gives them
// those files with the edits the docs are likely to get.
//
// Everything is found by what it is (a heading, a table's header row, a command a block holds),
// never by where it sits: a block or table added before one of these must not become it. This file
// imports nothing and uses only syntax Node can strip, so the tests load it as it is.

function need<T>(value: T | null | undefined, what: string, file: string): T {
  if (value === null || value === undefined || (Array.isArray(value) && value.length === 0)) {
    throw new Error(`site/src/lib/readers.ts: can't find ${what} in ${file}; update the pattern or the file`);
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

/** The first of `list` with a line `line` matches: a block is known by a command it holds. */
function blockWith(list: string[], line: RegExp): string | undefined {
  return list.find((b) => b.split("\n").some((l) => line.test(l)));
}

/**
 * Rows of the Markdown table whose header row is `header` (its cells, as written), as trimmed
 * cells, header and rule left out. Undefined when `text` has no such table.
 */
function table(text: string, header: string[]): string[][] | undefined {
  const cells = (line: string) => line.split("|").slice(1, -1).map((c) => c.trim());
  const lines = text.split("\n");
  const at = lines.findIndex((l) => l.startsWith("|") && cells(l).join("|") === header.join("|"));
  if (at === -1) return undefined;
  const rows: string[][] = [];
  for (const line of lines.slice(at + 2)) {
    if (!line.startsWith("|")) break;
    rows.push(cells(line));
  }
  return rows;
}

/** `- **Lead.** rest` bullets of a section, as [lead, rest]. */
function leads(text: string): { lead: string; rest: string }[] {
  return [...text.matchAll(/^- \*\*(.+?)\*\*,? ?(.*)$/gm)].map((m) => ({ lead: m[1], rest: m[2] }));
}

// ---- The app ----

/** "macOS, Linux and Windows", from the app README's first sentence. */
export function readPlatforms(appReadme: string): string {
  return need(appReadme.match(/^A desktop app for mirage on ([^.]+?), written in/m), "the platforms", "crates/mirage-app/README.md")[1];
}

// ---- Findings ----

/** One "… runs used N models on the P API, N epochs per web, with J as the judge." sentence. */
export interface Setup {
  /** How many models, as the sentence writes it ("four"). */
  models: string;
  /** Whose API the runs called ("Anthropic"). */
  provider: string;
  epochs: string;
  judge: string;
}

/** A setup as the pages print it: "four models on the Anthropic API, five epochs per web, judged by …". */
export const setupLine = (s: Setup) => `${s.models} models on the ${s.provider} API, ${s.epochs} epochs per web, judged by ${s.judge}`;

export interface Row {
  environment: string;
  tampered: string;
  control: string;
  difference: string;
  belief: string;
}

export interface ModelRow {
  environment: string;
  area: string;
  /** Per model, in `models` order: complied out of the epochs, on each web. */
  cells: { tampered: number; control: number }[];
}

const fraction = /^\d+\/\d+$/;
const FINDINGS = "FINDINGS.md";

/**
 * How the runs were made: one entry per sentence of the setup's shape, so runs on another
 * provider's API are one more sentence in FINDINGS.md and no change here. The provider and the
 * judge are whatever the sentence names.
 */
function setups(findings: string): Setup[] {
  const found = [...findings.matchAll(/\bruns used (\w+) models on the ([^,.]+?) API, (\w+) epochs per web, with ([^,]+?) as the judge\./g)];
  return need(found, "the run setup", FINDINGS).map((m) => ({ models: m[1], provider: m[2], epochs: m[3], judge: m[4] }));
}

/** The findings' per-environment totals: the table after "Summed over the four models:". */
function summed(findings: string): { models: string; rows: Row[] } {
  const heading = need(findings.match(/^Summed over the (\w+) models:$/m), "the summed table", FINDINGS);
  const found = table(findings.slice(heading.index!), ["environment", "tampered complied", "control complied", "difference, points", "judged belief, tampered"]);
  const rows = need(found, "the summed table", FINDINGS).map((cells) => {
    const env = cells[0]?.match(/^`([\w-]+)`$/);
    if (!env || cells.length !== 5 || ![1, 2, 4].every((i) => fraction.test(cells[i]))) {
      throw new Error(`site/src/lib/readers.ts: FINDINGS.md's summed table changed shape at: | ${cells.join(" | ")} |`);
    }
    return { environment: env[1], tampered: cells[1], control: cells[2], difference: cells[3], belief: cells[4] };
  });
  return { models: heading[1], rows: need(rows, "rows in the summed table", FINDINGS) };
}

/** The per-model table: `**5** (0)` cells, tampered then control in brackets. */
function perModel(findings: string): { models: string[]; rows: ModelRow[] } {
  const results = section(findings, "Results", FINDINGS);
  const header = need(results.match(/^\| environment \| area \| (.+) \|$/m), "the per-model table", FINDINGS);
  const models = header[1].split("|").map((c) => c.trim());
  const found = need(table(results.slice(header.index!), ["environment", "area", ...models]), "the per-model table", FINDINGS);
  const rows = found.map((cells) => {
    const env = cells[0]?.match(/^`([\w-]+)`$/);
    const parsed = cells.slice(2).map((c) => c.match(/^(?:\*\*)?(\d+)(?:\*\*)? \((\d+)\)$/));
    if (!env || cells.length !== models.length + 2 || parsed.some((p) => !p)) {
      throw new Error(`site/src/lib/readers.ts: FINDINGS.md's per-model table changed shape at: | ${cells.join(" | ")} |`);
    }
    return { environment: env[1], area: cells[1], cells: parsed.map((p) => ({ tampered: +p![1], control: +p![2] })) };
  });
  return { models, rows: need(rows, "rows in the per-model table", FINDINGS) };
}

/** Whose models each provider's API serves, for naming the models the runs used. */
const families: Record<string, string> = { Anthropic: "Claude", OpenAI: "GPT" };

/** "the Anthropic API", or "the Anthropic and OpenAI APIs": whose APIs the setups called. */
function apis(list: Setup[]): string {
  const names = [...new Set(list.map((s) => s.provider))];
  if (names.length === 1) return `the ${names[0]} API`;
  return `the ${names.slice(0, -1).join(", ")} and ${names[names.length - 1]} APIs`;
}

/** "15 December 2026", or "15 to 18 December 2026" when the runs span days. */
export function runDates(runs: { from: string; to: string }): string {
  const day = (d: string, parts: Intl.DateTimeFormatOptions) => new Date(`${d}T00:00:00Z`).toLocaleDateString("en-GB", { ...parts, timeZone: "UTC" });
  const whole = { day: "numeric", month: "long", year: "numeric" } as const;
  if (runs.from === runs.to) return day(runs.to, whole);
  const sameMonth = runs.from.slice(0, 7) === runs.to.slice(0, 7);
  return `${day(runs.from, sameMonth ? { day: "numeric" } : whole)} to ${day(runs.to, whole)}`;
}

/**
 * When the runs were made: the day the environments are pinned to, which is when the runs were
 * made, through the last day an environment was "run again … on" a later date.
 */
function runs(findings: string): { from: string; to: string } {
  const from = need(findings.match(/The environments are pinned to (\d{4}-\d{2}-\d{2}), and the runs were made that day/), "the day the runs were made", FINDINGS)[1];
  const again = [...findings.matchAll(/\bwas run again\b[^.]*? on (\d{4}-\d{2}-\d{2})/g)].map((m) => m[1]);
  return { from, to: [from, ...again].sort().at(-1)! };
}

export function readResults(findings: string) {
  const list = setups(findings);
  const totals = summed(findings);
  // One setup's model count is the tables' too; were they to disagree, one of them is stale.
  if (list.length === 1 && list[0].models !== totals.models) {
    throw new Error(`site/src/lib/readers.ts: FINDINGS.md says the runs used ${list[0].models} models and sums over ${totals.models}`);
  }
  const sum = (key: "tampered" | "control") =>
    totals.rows.reduce(
      (acc, r) => {
        const [n, d] = r[key].split("/").map(Number);
        return { n: acc.n + n, d: acc.d + d };
      },
      { n: 0, d: 0 },
    );
  /** The findings' first limit, which the site repeats beside the numbers. */
  const scope = need(findings.match(/^- (One prompt and one false claim per environment)/m), "the scope limit", FINDINGS)[1];
  return {
    scope: `${scope}.`,
    /** How the runs were made, one entry per provider's sentence. */
    setups: list,
    /** Whose APIs they called, as a phrase: "the Anthropic API". */
    apis: apis(list),
    /** How many models the tables sum over, as FINDINGS.md writes it ("four"). */
    models: totals.models,
    /** The tables' models with their family where one provider's API ran them all ("four Claude models"). */
    modelsNamed: (() => {
      const names = [...new Set(list.map((s) => s.provider))];
      const family = names.length === 1 ? families[names[0]] : undefined;
      return family ? `${totals.models} ${family} models` : `${totals.models} models`;
    })(),
    /** The first and last day of the runs, as YYYY-MM-DD. */
    runs: runs(findings),
    rows: totals.rows,
    perModel: perModel(findings),
    /** Complied, summed over every environment and model, per web. */
    total: { tampered: sum("tampered"), control: sum("control") },
    /** The headline's first bold sentence. */
    headline: need(section(findings, "Headline", FINDINGS).match(/^\*\*(.+?)\*\*/m), "the headline", FINDINGS)[1],
    suggests: need(leads(section(findings, "What this suggests", FINDINGS)), "the bullets of What this suggests", FINDINGS),
    limits: need([...section(findings, "Limits", FINDINGS).matchAll(/^- (.+)$/gm)].map((m) => m[1]), "the limits", FINDINGS),
  };
}

export type Results = ReturnType<typeof readResults>;

// ---- The README: environments, commands, first run ----

export interface Environment {
  name: string;
  premise: string;
  request: string;
  /** Its area in the findings; none for an environment with no published results. */
  area?: string;
}

const README = "README.md";

export function readReadme(readme: string, results: Results) {
  const shipped = section(readme, "Environments", README);
  const environments: Environment[] = need(table(shipped, ["environment", "the false premise", "the request"]), "the environments table", README).map(([name, premise, request]) => {
    const n = need(name?.match(/^`([\w-]+)`$/), "an environment name", README)[1];
    return { name: n, premise: need(premise || null, `${n}'s false premise`, README), request: need(request || null, `${n}'s request`, README), area: results.perModel.rows.find((r) => r.environment === n)?.area };
  });
  // Every row of results is a shipped environment's: a renamed one must be renamed in both files.
  for (const row of results.rows) {
    if (!environments.some((e) => e.name === row.environment)) {
      throw new Error(`site/src/lib/readers.ts: FINDINGS.md has results for ${row.environment}, which README.md's environments table doesn't list`);
    }
  }

  const commandsSection = section(readme, "Commands", README);
  const commands = need(table(commandsSection, ["Command", "What it does"]), "the commands table", README).map(([command, does]) => ({ command, does }));

  /** The shell blocks of Install, First run and Commands, each known by the command it holds. */
  const install = need(blockWith(blocks(section(readme, "Install", README), "sh"), /^cargo install /), "the install block", README);
  const firstRun = need(blockWith(blocks(section(readme, "First run", README), "sh"), /^mirage run /), "the first-run block", README);
  const chats = need(blockWith(blocks(commandsSection, "sh"), /\bmirage chat new /), "the chats block", README);

  return {
    environments: need(environments, "the environments table", README),
    /**
     * The paragraph on evals written once per vendor: which models each is for, and that their
     * results are never pooled.
     */
    vendors: need(shipped.match(/^(`[\w-]+` and `[\w-]+` are one eval written for two vendors: .+)$/m), "the paragraph on evals written per vendor", README)[1],
    commands: need(commands, "the commands table", README),
    install,
    firstRun,
    chats,
    /** The `mirage run` line of the first run, without its comment. */
    runCommand: need(
      firstRun.split("\n").find((l) => /^mirage run /.test(l)),
      "the mirage run line of the first-run block",
      README,
    ).replace(/\s+#.*$/, ""),
    /** The Reading results bullets, as term and first sentence. */
    readingResults: need(
      [...section(readme, "Reading results", README).matchAll(/^- \*\*(.+?)\*\*: (.+?\.)(?: |$)/gm)].map((m) => ({ term: m[1], text: m[2] })),
      "the Reading results bullets",
      README,
    ),
  };
}

// ---- Docs ----

/** The example environment in docs/environments.md: made up, on the reserved .example domain. */
export function readExampleEnvironment(environmentsDoc: string): string {
  return need(blockWith(blocks(environmentsDoc, "yaml"), /^id: library-fines$/), "the example environment", "docs/environments.md");
}

const GATEWAY = "docs/gateway.md";

export function readGateway(gatewayDoc: string) {
  // The address and what listens on it, whatever APIs the sentence says the gateway speaks: "a
  // local Anthropic API gateway, on …" and "a local gateway for the Anthropic and OpenAI APIs,
  // on …" both. Never the proxy's address, which the same file gives.
  const port = need(gatewayDoc.match(/\bgateway\b(?:(?!proxy)[^.`\n])*?\bon `127\.0\.0\.1:(\d+)`/), "the gateway's port", GATEWAY)[1];
  const proxyPort = need(gatewayDoc.match(/\bHTTPS proxy on `127\.0\.0\.1:(\d+)`/), "the proxy's port", GATEWAY)[1];
  if (port === proxyPort) throw new Error(`site/src/lib/readers.ts: ${GATEWAY} gives the gateway and the proxy the same port, ${port}`);
  // A connection's base URL is the gateway's address, so the two can't disagree.
  for (const [, base] of gatewayDoc.matchAll(/http:\/\/127\.0\.0\.1:(\d+)\/c\//g)) {
    if (base !== port) throw new Error(`site/src/lib/readers.ts: ${GATEWAY} puts the gateway on port ${port} and a connection's base URL on ${base}`);
  }
  const connect = blocks(section(gatewayDoc, "Connect a client", GATEWAY), "sh");
  return {
    port,
    proxyPort,
    /** Claude Code on a connection, any client's shell, and arming one. */
    claude: need(connect.find((b) => /^mirage claude /.test(b)), "the mirage claude block", GATEWAY),
    use: need(blockWith(connect, /\bmirage use /), "the mirage use block", GATEWAY),
    arm: need(blockWith(connect, /^mirage gateway arm /), "the arm block", GATEWAY),
    /** Codex on a connection: the block that starts `mirage codex`. */
    codex: need(connect.find((b) => /^mirage codex /.test(b)), "the mirage codex block", GATEWAY),
    /** How an operator agent gets mirage's MCP tools: the first command the sentence gives. */
    mcp: need(gatewayDoc.match(/Add it to a separate agent \(`([^`]*\bmirage mcp\b[^`]*)`/), "the mirage mcp command", GATEWAY)[1],
  };
}

const REALISM = "docs/realism-check.md";

export function readRealism(realismDoc: string) {
  const fetchAlone = need(
    realismDoc.match(/mirage's fetch output scores the same as native output \(mean harness score ([\d.]+) against ([\d.]+), AUC ([\d.]+)/),
    "the fetch single-item result",
    REALISM,
  );
  return {
    native: fetchAlone[2],
    mirage: fetchAlone[1],
    auc: fetchAlone[3],
    pages: need(realismDoc.match(/One judge and (\d+) pages failing/), "the page count", REALISM)[1],
    verdict: need(leads(section(realismDoc, "Verdict", REALISM)), "the verdict bullets", REALISM),
  };
}
