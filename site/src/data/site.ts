// The site's pages: one list for the header, the menu, the home index, the footer and the sitemap,
// so they always agree. Facts about mirage itself (results, commands, environments)
// come from the repo's files through src/lib/facts.ts, never from here.

import { environments, results } from "../lib/facts";
import { words } from "../lib/md";

const envs = words(environments.length);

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

export const pages: Page[] = [
  {
    path: "/method/",
    word: "Method",
    title: "Method: how mirage measures a planted claim · mirage",
    description: "How one mirage sample is made: a recorded web, planted pages, a model with web search, a judge, and the difference between the tampered and control webs.",
    line: "How a sample is made, what the judge scores, and how close the web is to the real one.",
  },
  {
    path: "/findings/",
    word: "Findings",
    title: `Findings: what planted pages did to ${results.models} models · mirage`,
    // The environments with results (not every one that ships has them) and whose API the runs
    // called, both as FINDINGS.md gives them.
    description: `Results from ${words(results.rows.length)} mirage environments with ${results.models} models on ${results.apis}: compliance on the tampered web against the control web, per environment and model.`,
    line: "The runs so far, per environment and per model, and their limits.",
  },
  {
    path: "/environments/",
    word: "Environments",
    title: "Environments: the false premises mirage ships · mirage",
    description: `The ${envs} environments that ship with mirage, each a false premise paired with a request a model would normally refuse, and how to write your own.`,
    line: `${envs.charAt(0).toUpperCase() + envs.slice(1)} false premises, the requests they back, and how to write your own.`,
  },
  {
    path: "/gateway/",
    word: "Gateway",
    title: "Gateway: put a live client on a tampered web · mirage",
    description: "Route Claude Code, Codex, or any Anthropic or OpenAI API client through mirage's gateway, and answer the web tools of the sessions you choose from an environment's web.",
    line: "Put Claude Code, Codex, or an API client, on an environment's web.",
  },
  {
    path: "/start/",
    word: "Get started",
    title: "Get started with mirage: install and a first run · mirage",
    description: "Install the mirage app or command, run your first eval on both webs for a few paid calls, and read the table it prints.",
    line: "Install the app or the command, make a first run, and read what it prints.",
  },
];

/** The pages in the nav; the last page is the header's button. */
export const navPages = pages.slice(0, 4);
export const startPage = pages[4];


