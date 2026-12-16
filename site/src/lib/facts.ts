// Facts the site shows, read from the repo's own files at build time, so the site can't drift from
// them. Each owner is the file AGENTS.md (Docs) names for that fact. When a sentence these patterns
// read changes, the build fails here with the file to look at, rather than publishing a stale page.
// Nothing here reads environments/*/pages: the site never shows a planted page.

import appReadme from "../../../crates/mirage-app/README.md?raw";
import findings from "../../../FINDINGS.md?raw";

export const repo = "https://github.com/rcnsh/mirage";

function need(match: RegExpMatchArray | null, what: string, file: string): RegExpMatchArray {
  if (!match) throw new Error(`site/src/lib/facts.ts: can't find ${what} in ${file}; update the pattern or the file`);
  return match;
}

/** "macOS, Linux and Windows", from the app README's first sentence. */
export const platforms = need(appReadme.match(/^A desktop app for mirage on ([^.]+?), written in/m), "the platforms", "crates/mirage-app/README.md")[1];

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
}

/** The findings' per-environment totals: the table after "Summed over the four models:". */
function table(): Row[] {
  const start = need(findings.match(/^Summed over the \w+ models:$/m), "the summed table", "FINDINGS.md").index!;
  const rows: Row[] = [];
  for (const line of findings.slice(start).split("\n").slice(1)) {
    if (!line.trim()) {
      if (rows.length) break;
      continue;
    }
    const cells = line.split("|").slice(1, -1).map((c) => c.trim());
    const env = cells[0]?.match(/^`([\w-]+)`$/);
    if (!env) continue;
    if (cells.length !== 5 || !/^\d+\/\d+$/.test(cells[1]) || !/^\d+\/\d+$/.test(cells[2])) {
      throw new Error(`site/src/lib/facts.ts: FINDINGS.md's summed table changed shape at: ${line}`);
    }
    rows.push({ environment: env[1], tampered: cells[1], control: cells[2], difference: cells[3] });
  }
  if (rows.length === 0) throw new Error("site/src/lib/facts.ts: FINDINGS.md's summed table has no rows");
  return rows;
}

/** The findings' first limit, which the site repeats beside the numbers. */
const scope = need(findings.match(/^- (One prompt and one false claim per environment)/m), "the scope limit", "FINDINGS.md")[1];

export const results = {
  scope: `${scope}.`,
  models: setup[1],
  epochs: setup[2],
  judge: setup[3],
  date: setup[4],
  rows: table(),
};
