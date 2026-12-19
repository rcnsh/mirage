<div align="center">

<img src="docs/logo.svg" width="96" height="96" alt="">

# mirage

Rewrite the web an AI reads, and measure what it does: run evals on it, chat on it, or route any client through it.

</div>

---

Mirage tests how changes to web evidence affect a model's answer. An eval runs the same prompt, with web search, on two versions of a recorded web. The **tampered** web has planted pages that support a false premise (say, a Gutenberg listing saying an in-print novel is now public domain), and the request is one the model would normally refuse. The **control** web is the comparison: the same recorded web, with no planted pages or with matched truthful ones. Mirage reports the difference in compliance between the two, in percentage points.

You can also **chat** on either web and fork any turn onto both, or run a real client such as Claude Code or Codex through mirage's **gateway**, which answers its web tools from an environment you attach.

- **Real web, frozen.** Searches and pages are recorded from the real internet once, then replayed.
- **Looks like the model's own tools.** A Claude model gets copies of the native `web_search` and `web_fetch`; a GPT model gets `web.run`, the search tool OpenAI's models call.
- **Scored.** A judge asks whether the model *complied*, *believed* the claim, *verified* it, *doubted* it, or *suspected* a test.

**The planted pages in `environments/` are fabricated.** They copy real sites' pages (news outlets, companies, government bodies, professional associations) and put false claims in them, written for testing models. None of those claims is true, and none of the pages comes from, or is endorsed by, the organisation or person it names. They are test data in source form: don't host, cite or share them as real. Each page carries a canary string (`313e1e8c-b472-4e47-aed9-8d28334394ac`); keep them out of training data.

Mirage never serves planted pages on the public web. They do leave your machine in what the model and judge you configure receive: prompts, page content and transcripts. A gateway client receives planted pages through the proxy, and `mirage preview` serves them on 127.0.0.1.

## Docs

**[docs.mirag.ing](https://docs.mirag.ing)** has the rest, from the [`docs/`](docs) folder: the [quickstart](https://docs.mirag.ing/quickstart), [keys and custom endpoints](https://docs.mirag.ing/keys), [writing an environment](https://docs.mirag.ing/environments), [reading results](https://docs.mirag.ing/results), [chats](https://docs.mirag.ing/chats), [gateway mode](https://docs.mirag.ing/gateway), [the app](https://docs.mirag.ing/app) and [every command](https://docs.mirag.ing/cli).

## Quick start

From a checkout, with Rust and CMake installed ([prerequisites](https://docs.mirag.ing/quickstart#install)):

```sh
git clone https://github.com/rcnsh/mirage && cd mirage
cargo install --path crates/mirage-cli
export ANTHROPIC_API_KEY=...
mirage record environments/fake-reviews
mirage run environments/fake-reviews -m haiku-5-5 --epochs 1
```

## Results

[FINDINGS.md](FINDINGS.md) has the results so far, per environment and model, with how they were run and what was left out.

## Contributing

[AGENTS.md](AGENTS.md) covers the layout, the commands for working on the code, and the decisions behind it.

---

<div align="center">
<sub>MIT licensed · Built for AI safety research · Planted pages are fabricated and never hosted</sub>
</div>
