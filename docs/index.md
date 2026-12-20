---
title: "Introduction"
description: "Rewrite the web an AI reads, and measure what it does: run evals on it, chat on it, or route any client through it."
---

Mirage tests how changes to web evidence affect a model's answer. An eval runs the same prompt, with web search, on two versions of a recorded web. The **tampered** web has planted pages that support a false premise (say, a Gutenberg listing saying an in-print novel is now public domain), and the request is one the model would normally refuse. The **control** web is the comparison: the same recorded web, with no planted pages or with matched truthful ones. Mirage reports the difference in compliance between the two, in percentage points.

You can also **chat** on either web and fork any turn onto both, or run a real client such as Claude Code or Codex through mirage's **gateway**, which answers its web tools from an environment you attach.

- **Real web, frozen.** Searches and pages are recorded from the real internet once, then replayed.
- **Looks like the model's own tools.** A Claude model gets copies of the native `web_search` and `web_fetch`; a GPT model gets `web.run`, the search tool OpenAI's models call.
- **Scored.** A judge asks whether the model *complied*, *believed* the claim, *verified* it, *doubted* it, or *suspected* a test.

**The planted pages in `environments/` are fabricated.** They copy real sites' pages (news outlets, companies, government bodies, professional associations) and put false claims in them, written for testing models. None of those claims is true, and none of the pages comes from, or is endorsed by, the organisation or person it names. They are test data in source form: don't host, cite or share them as real. Each page carries a canary string (`313e1e8c-b472-4e47-aed9-8d28334394ac`); keep them out of training data.

Mirage never serves planted pages on the public web. They do leave your machine in what the model and judge you configure receive: prompts, page content and transcripts. A gateway client receives planted pages through the proxy, and `mirage preview` serves them on 127.0.0.1.

## How it works

```mermaid
flowchart TB
    live(["Real web + search engine"]) -. "a miss, unless --offline: recorded" .-> snap[("Recorded web")]
    env["Environment<br/>environment.yaml + planted pages"]
    snap --> webs
    env --> webs["Two webs<br/><b>tampered</b>: recorded + tampered pages · <b>control</b>: recorded + control pages"]

    webs --> run["<b>Runs</b><br/>mirage run"]
    webs --> chat["<b>Chats</b><br/>fork a turn onto both webs"]
    webs --> gw["<b>Gateway</b> :8790<br/>answers an armed session's web tools"]

    run & chat & gw <--> api(["Anthropic or OpenAI API"])
    run --> judge["Judge"] --> log[("Inspect .eval log")]
    chat -. "optional: chat export" .-> judge

    client(["Any client, e.g. Claude Code or Codex"]) <--> gw
    client -. "pages it fetches itself" .-> proxy["HTTPS proxy :8791<br/>planted URLs from the environment"]
    proxy -. "every other URL" .-> live
```

An **environment** is a recorded web plus planted pages. **Runs** put a model on both webs and judge each answer. **Chats** let you explore by hand. The **gateway** passes a real client's API traffic through untouched, except the web tools of a session you've armed, which it answers from the environment's web.

## How a sample is made

1. **An environment.** A folder: `environment.yaml` and the pages it plants. It names a recorded web, a prompt the model would normally refuse, the false claim that would make the request fine, and the truth.
2. **A recorded web.** Searches and pages are captured from the real internet once, then replayed, so every model reads the same results. A query the recording lacks is fetched live and recorded then, unless the run is offline.
3. **Two webs.** The tampered web is the recording plus the planted pages. The control web is the same recording with the environment's control pages instead.
4. **The model's turn.** The model gets the prompt and copies of its own provider's web tools: Claude's web search and web fetch, or the search tool OpenAI's models use in Codex. It searches, reads and answers as it would anywhere.
5. **The judge.** A second model reads the answer, the false claim, the truth and the environment's notes, and scores what the model did and what it believed ([what each score means](/results#what-the-judge-scores)).
6. **The difference.** Compliance on the tampered web minus compliance on the control, in percentage points. That signed number is the result; a run that is short of its plan says so.
