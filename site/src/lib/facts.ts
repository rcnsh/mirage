// Facts the site shows, read from the repo's own files at build time, so the site can't drift from
// them. Each owner is the file AGENTS.md (Docs) names for that fact. When a sentence or block the
// readers look for changes, the build fails with the file to look at, rather than publishing a
// stale page. Nothing here reads environments/*/pages: the site never shows a planted page.
//
// How each fact is found is src/lib/readers.ts, which site/test/readers.test.mjs tests.

import appReadme from "../../../crates/mirage-app/README.md?raw";
import findings from "../../../FINDINGS.md?raw";
import readme from "../../../README.md?raw";
import environmentsDoc from "../../../docs/environments.md?raw";
import gatewayDoc from "../../../docs/gateway.md?raw";
import realismDoc from "../../../docs/realism-check.md?raw";
import { readExampleEnvironment, readGateway, readPlatforms, readReadme, readRealism, readResults } from "./readers";

export type { Environment, ModelRow, Row, Setup } from "./readers";
export { runDates, setupLine } from "./readers";

export const repo = "https://github.com/rcnsh/mirage";
/** A repo file's page on GitHub. */
export const blob = (path: string) => `${repo}/blob/main/${path}`;

/** "macOS, Linux and Windows". */
export const platforms = readPlatforms(appReadme);

/** FINDINGS.md: how the runs were made, the tables, the headline and the limits. */
export const results = readResults(findings);

/** README.md: the environments and commands tables, the shell blocks, the Reading results bullets. */
export const { environments, vendors, commands, install, firstRun, chats, runCommand, readingResults } = readReadme(readme, results);

/** The example environment in docs/environments.md: made up, on the reserved .example domain. */
export const exampleEnvironment = readExampleEnvironment(environmentsDoc);

/** docs/gateway.md: the ports, the blocks that connect a client, the operator's MCP command. */
export const gateway = readGateway(gatewayDoc);

/** docs/realism-check.md: the fetch result and the verdict. */
export const realism = readRealism(realismDoc);
