# The mirag.ing site: design

The plan the site is built to. Read it before changing a page, so later passes stay in one system.
The brand itself (the Reflection direction, its palette, Jost and DM Mono, the Horizon mark) is
fixed in AGENTS.md; this file is how the site uses it.

## Brief

- **Subject:** mirage, an open-source tool that tests whether planted web pages change what a
  model will do.
- **Audience:** people who run evals and AI-safety research, and people deciding whether to
  trust a result.
- **Job:** say what mirage measures in three seconds, show the result honestly, and get a reader
  to a first run.
- **Constraints:** facts come from the repo at build time (`src/lib/facts.ts`); no planted page
  is ever shown; numbers carry their denominators.
- **Scale of theatre:** a research tool's site. No loader, one WebGL effect (the water), a
  quiet fade between pages. The craft is in the type, the layout and the horizon. No smooth scrolling and no pointer effects on the water.

## Concept

Three candidates:

| | Idea | Anchor | O / F / Fe / P |
|---|---|---|---|
| A. The horizon (name) | Every page stands on a horizon: the word above, its reflection below, as every sample has its tampered run above and its control below | the name, the brand's reflection, and the paired design | 4 / 5 / 4 / 1 |
| B. Search results (material) | The site is set as a results page and a fetched document | mirage's web tools | 3 / 3 / 4 / 3 (and it imitates a search engine's look) |
| C. In pairs (formal) | Everything appears twice, side by side, left and right | tampered and control | 3 / 4 / 5 / 3 |

Picked A: it is the brand already, it carries the method (above the line is the claim, below is
the comparison), and it gives every page and the 404 something to do.

```
Idea:        Every page stands on a horizon: what the model is shown above the line, what it is compared with below.
Metaphor:    a mirage over water: a word, the line, its rippling reflection.
Signature:   the live reflection of each page's word on its horizon (scripts/reflection.ts). Between pages the content folds toward its horizon and fades (above the line sinks, below rises), then the next page unfolds from its own line and its reflection arrives stirred and settles (motion/horizon.ts, motion/water.ts). The header stays put; there is no overlay.
Emotion:     calm, exact, a little uncanny.
Motion verb: rise to the line and settle; reflections ripple and still.
Screenshot:  a page word on the horizon with its live reflection; the findings chart, tampered bars rising above the line and control bars (none) hanging below.
```

## System

**Palette** (tokens.css): ground `#edf0f3`, sky `#e6ebf0`, sea `#e2e8ee` (below a horizon), surface
`#f8fafb`, ink `#1a2230`, ink-2 `#323e4c`, slate `#55626f` (muted, AA on ground), line `#d2dae2`,
steel `#5a7894` (reflections, control), steel-ink `#4a6681` (steel for text). Above the line is ink; below it is steel. That rule holds
for the wordmark, the numbers, the chart and the tampered/control pairs.

**Type:** Jost 200 for every word on a horizon (wordmark, page words, big numbers, page names),
Jost 300 for statements and headings, Jost 400 for text; DM Mono for labels that name something
(a web, a port, a date, a score, an environment). Self-hosted, latin subset. Display tracking
-0.035em, statements -0.015em.

**Grid:** 12 columns, gutter `clamp(16px, …, 40px)`, max 1360. Two strong lines: column 1
(section titles, asides) and column 6 (the content). Six columns under 860 px. Section padding
varies: `section` for chapters, `tight` for tables and notes.

**Shape:** 10 px radius on images, code and nodes; pills for buttons; nothing else is rounded.

**Motion:** GSAP on one ticker, which the water rides; scrolling is the browser's own, with no smooth-scroll library. Eases: expo
out to rise, expo in-out for the horizon, power3 for small UI. Motion on load only, at the top of each page: the page word rises from its line (`clip`, so the
reflection can measure it) and the home headline's lines rise. Nothing else animates as you
scroll, except the findings chart, whose bars rise out of the line when it comes into view
(`data-tide`). Scroll-triggered reveals elsewhere were overused and are gone; add one only where
the motion carries meaning. Reduced motion: no reveals, still water, a
short fade for transitions.

**Interaction, one treatment per role:**
- Buttons: the fill rises from the bottom edge, as water to the horizon; arrows travel.
- Nav: a horizon line draws under the word; the current page keeps it.
- Page links (the home index): the line draws under the word and its reflection rises
  into the water below. On touch the line is drawn at rest.
- Inline links: underlined at rest; a band rises under the text.
- Utility (GitHub icon, footer, copy buttons): colour and a light ground.

**At rest:** the water moves (uTime), and scrolling stirs it before
it settles (`motion/water.ts`). It stops off screen and under reduced motion.

## Pages

| Page | Sections (layout family) |
|---|---|
| `/` | poster hero on the horizon · asymmetric pair (every sample runs twice) · data (the totals above and below a line) · full-width media (the app) · index list of the pages |
| `/findings/` | statement (the headline) · horizon chart · tables · numbered takeaways · limits |
| `/start/` | install · first run · terms · command table |
| `/404` | a reflection with nothing above it |

How mirage works, writing environments, the gateway, chats, the app and every command are the
docs, at https://docs.mirag.ing (built from `docs/` with Mintlify). The navigation (`nav` in
`src/data/site.ts`) lists Docs beside the site's own pages, and the Worker answers the old
`/method/`, `/environments/` and `/gateway/` with a 301 to the docs (the home page, the shipped environments and gateway mode).

## Genericness test

- A centred hero over a gradient: the wordmark is centred because it is the brand image, but the
  headline and lede sit on the grid's two lines, and the "gradient" is the sky and the sea split
  at a real line.
- Eyebrows above every heading: dropped. Mono labels only where they name something real.
- Three feature cards for run, chat, gateway: replaced by an index of the pages and the docs,
  answering in the reflection hover.
- Between pages: a short fade and settle rather than a full-screen overlay, which read as jarring.
