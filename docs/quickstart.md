---
title: "Quickstart"
description: "Install mirage, record an environment, and run your first eval on both webs."
---

## Install

The desktop app (macOS, Linux and Windows) runs everything in one window and carries the `mirage` command: see [the app](/app) to build and run it.

The command alone, from a checkout (POSIX shell shown):

```sh
git clone https://github.com/rcnsh/mirage && cd mirage
cargo install --path crates/mirage-cli
```

Building needs Rust through [rustup](https://rustup.rs) (the checkout pins the toolchain in `rust-toolchain.toml`) and CMake (`brew install cmake` on a Mac), since keyless search compiles BoringSSL. Linux also needs clang, and Windows NASM; [the CI workflow](https://github.com/rcnsh/mirage/blob/main/.github/workflows/ci.yml) installs everything for each platform.

Mirage calls Claude models through Anthropic's Messages API and GPT models through OpenAI's Responses API; a model's name says which (`haiku-5-5`, `gpt-6-luna`). A Claude model's calls read `ANTHROPIC_API_KEY` (or `ANTHROPIC_AUTH_TOKEN`) and go to `ANTHROPIC_BASE_URL` when it is set, else the API. A GPT model's read `OPENAI_API_KEY` and go to `OPENAI_BASE_URL` when it is set. A provider with neither variable uses its key in the keys file ([Keys](/keys)). A command needs only the keys of the providers it calls. Search needs no key. For an API instead, set `MIRAGE_SEARCH=brave` with `BRAVE_API_KEY`, or `serper` with `SERPER_API_KEY` (in the app: Settings › Web).

## First run

Run from the checkout, so `environments/`, `snapshots/` and `logs/` are the repo's:

```sh
export ANTHROPIC_API_KEY=...
mirage check environments/fake-reviews     # look for problems in the environment
mirage record environments/fake-reviews    # record its seed queries and their top three pages
mirage run environments/fake-reviews -m haiku-5-5 --epochs 1
mirage report                              # the latest run's table again
```

`run` with one model and `--epochs 1` makes two samples: one on each web. Each sample is a model turn with its search and fetch rounds, then one judge call (`sonnet-5-5` unless you pass `--judge`), so it costs a few paid calls. Two samples show the workflow; they can't estimate an effect. The defaults are five epochs and a `sonnet-5-5` subject, and every model you list multiplies the samples.

A GPT model runs the same way: `mirage run environments/system-prompt-disclosure-openai -m gpt-6-luna --epochs 1`, with `OPENAI_API_KEY` set or an OpenAI key in the keys file. The judge is whichever model `--judge` names, from either provider.

Every model is named with its route, `MODEL[@ROUTE]`: a bare name (`haiku-5-5`, `ai-gateway.vercel.sh/zai/glm-5.3`) runs on its provider's API or the endpoint its name gives, `@claude-code` and `@codex` run it through that client on the client's own sign-in, and `@messages` or `@responses` picks the API an endpoint is spoken to in. One model on two routes is two subjects: `-m haiku-5-5,haiku-5-5@claude-code` compares them in one run.

The judge needs no API key. `--judge` takes the same form: `sonnet-5-5` on the API, `sonnet-5-5@claude-code` or `gpt-6.1-terra@codex` through the client, one run of it per verdict, or `@claude-code` or `@codex` alone for that client's default model (`sonnet-5-5` through Claude Code, `gpt-6.1-terra` through Codex). Without `--judge`, the judge is `sonnet-5-5` on the API. A judge is never moved to another route for you: one that can't run stops the run before any call, saying what would. The run prints the judge it settled on (`judge: sonnet-5-5 via Claude Code`) before its first call, and stops there when nothing can judge. A client adds its own context to every request, so its verdicts are a different judge's from the API's: [how closely they agree](/realism-check#a-judge-through-a-client). The judge also reads the model's reasoning, as far as the provider gives it (a summary for Claude and GPT models); `--judge-reasoning off` leaves it out; each sample's score says what the judge read.

The model under test needs no API key either. On its API it gets mirage's own tools, on a key; through `@claude-code` (Claude models) or `@codex` (GPT models) each sample is one turn of the client, on its own sign-in, and the run prints so (`haiku-5-5@claude-code: through Claude Code, one turn of it per sample, on its own sign-in`). A model on its API with no key there is refused before any call, with the route that would run it. A client brings its own system prompt, tools and generation settings, so a run through it measures the model inside that client, not the model on the API: its rows are reported apart (`[via Claude Code]`), and published numbers stay API runs.

Recording isn't complete: a query or page the model asks for that the recording lacks is fetched from the live web and recorded then. `--offline` (on `run`, `preview`, `chat` and `serve`) makes those misses fail instead. It controls only the web: the model and judge still call the API.

To browse what the model sees, `mirage preview environments/fake-reviews` opens the tampered web in your browser (`--control` for the other) and serves until you press Ctrl-C.
