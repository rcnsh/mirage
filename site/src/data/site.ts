// The site's pages and its navigation: one list for the header, the menu, the home index and the
// footer, so they always agree, and the pages alone for the sitemap and llms.txt. Facts about mirage
// itself (results, commands) come from the repo's files through src/lib/facts.ts, never from here.

import { docs, results } from "../lib/facts";
import { words } from "../lib/md";

/** The home page's title and description, which every other page falls back on. */
export const home = {
  title: "mirage: test whether planted web pages change what an AI model will do",
  description:
    "Open-source research tool. mirage runs one prompt on a tampered web, where planted pages back a false claim, and on a control web, and reports the difference.",
};

/**
 * What mirage is, as search and agents read it (JSON-LD `keywords`): each phrase appears in the
 * home page's own copy.
 */
export const keywords = ["AI-safety research tool", "tampered web", "planted pages", "web search", "false claim"];

export interface Page {
  path: string;
  /** The page's word: its title on the horizon and its name in the nav. */
  word: string;
  /** The nav label, when it differs from the word. */
  label?: string;
  /** The document title. */
  title: string;
  /** Meta description, 120 to 160 characters. */
  description: string;
  /** One line for the home index. */
  line: string;
}

const findings: Page = {
  path: "/findings/",
  word: "Findings",
  title: `Findings: what planted pages did to ${results.modelsNamed} · mirage`,
  // The environments with results (not every one that ships has them) and whose API the runs
  // called, both as FINDINGS.md gives them.
  description: `Results from ${words(results.rows.length)} mirage environments with ${results.modelsNamed} on ${results.apis}: compliance on the tampered web against the control web, per environment and model.`,
  line: "The runs so far, per environment and per model, and their limits.",
};

export const startPage: Page = {
  path: "/start/",
  word: "Get started",
  title: "Get started with mirage: install and a first run · mirage",
  description: "Install the mirage app or command, run your first eval on both webs for a few paid calls, and read the table it prints.",
  line: "Install the app or the command, make a first run, and read what it prints.",
};

/** The site's own pages, which have a Markdown copy and a place in the sitemap. */
export const pages: Page[] = [findings, startPage];

/** An entry in the navigation: one of the site's pages, or the docs. */
export interface NavItem {
  href: string;
  name: string;
  /** One line for the home index. */
  line: string;
}

const item = (p: Page): NavItem => ({ href: p.path, name: p.label ?? p.word, line: p.line });

/** The navigation, in order; the start page is the header's button. */
export const nav: NavItem[] = [
  { href: `${docs}/`, name: "Docs", line: "How a sample is made, writing environments, the gateway, chats, the app and every command." },
  item(findings),
  item(startPage),
];

/** The header's links, beside its button. */
export const navLinks = nav.filter((n) => n.href !== startPage.path);
