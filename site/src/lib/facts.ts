// Facts the site shows, read from the repo's own files at build time, so the site can't drift from
// them. Each owner is the file AGENTS.md (Docs) names for that fact. When a sentence or block the
// readers look for changes, the build fails with the file to look at, rather than publishing a
// stale page. Nothing here reads environments/*/pages: the site never shows a planted page.
//
// How each fact is found is src/lib/readers.ts, which site/test/readers.test.mjs tests.

import appReadme from "../../../crates/mirage-app/README.md?raw";
import findings from "../../../FINDINGS.md?raw";
import quickstart from "../../../docs/quickstart.md?raw";
import cli from "../../../docs/cli.md?raw";
import resultsDoc from "../../../docs/results.md?raw";
import shipped from "../../../docs/shipped-environments.md?raw";
import { checkShipped, readCommands, readPlatforms, readQuickstart, readReadingResults, readResults } from "./readers";

export type { ModelRow, Row, Setup } from "./readers";
export { runDates, setupLine } from "./readers";

export const repo = "https://github.com/rcnsh/mirage";
/** A repo file's page on GitHub. */
export const blob = (path: string) => `${repo}/blob/main/${path}`;

/** The docs site, built from docs/: `docs/X.md` is served at `${docs}/X`, and `index` at the root. */
export const docs = "https://docs.mirag.ing";
/** A docs page by its file's name in docs/, without `.md`. */
export const doc = (page: string) => `${docs}/${page}`;

/** "macOS, Linux and Windows". */
export const platforms = readPlatforms(appReadme);

/** FINDINGS.md: how the runs were made, the tables, the headline and the limits. */
export const results = readResults(findings);
// A renamed environment must be renamed in both files.
checkShipped(shipped, results);

/** docs/quickstart.md: the install block, the first-run block and its `mirage run` line. */
export const { install, firstRun, runCommand } = readQuickstart(quickstart);

/** docs/cli.md: the commands table. */
export const commands = readCommands(cli);

/** docs/results.md: the Reading results bullets. */
export const readingResults = readReadingResults(resultsDoc);
