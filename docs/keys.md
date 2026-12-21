---
title: "Keys and endpoints"
description: "Where mirage keeps API keys, which key a command uses, and how to call models on a custom endpoint."
---

The app and the `mirage` command keep API keys in one file, `~/.mirage/keys.toml` (`keys.toml` in `MIRAGE_HOME`), on every platform. The app's Settings › Accounts writes it, and you can edit it by hand: a change from Settings keeps your comments. It has one section per key, headed by the provider (`anthropic`, `openai`, `brave`, `serper`) and a name of your choosing (lowercase letters, digits and hyphens, at most 32 characters):

```toml
[anthropic.work]
key = "sk-ant-…"
default = true

[anthropic.personal]
key = "sk-ant-…"

[brave.main]
key = "…"
```

A provider's default is its only key, or the one marked `default = true`. With several keys and none marked, or more than one marked, it has no default, and a command that needs one says so and lists them.

For each provider a command uses the first of these it finds:

1. the saved key named for the command: `--key anthropic=work` (on `run`, `record`, `preview`, and `chat` before its subcommand: `mirage chat --key anthropic=work send …`; repeat it for another provider). A name the file doesn't have stops the command before it calls anything.
2. the environment's variables for the provider.
3. the provider's default in the file.

The app is the other way round: a key saved in Settings › Accounts wins over the login shell's variables, since those are a standing setting nobody chose for the app.

A key from the file is sent to its provider's own API only (`api.anthropic.com`, `api.openai.com`), never to the environment's `ANTHROPIC_BASE_URL` or `OPENAI_BASE_URL`. A run's log records where each key came from (a saved key's name, or the environment), never the key.

The file is plain text that only you can read: mirage creates it that way (mode `600` on macOS and Linux; on Windows its owner's alone, whatever its folder allows) and puts it back when it finds it readable by others. That keeps other users out, not programs running as you ([known gaps](https://github.com/rcnsh/mirage/blob/main/AGENTS.md#known-gaps)).

## Custom endpoints

A gateway or server that speaks Anthropic's Messages API or OpenAI's Responses API (Vercel's AI Gateway, OpenRouter, a LiteLLM proxy, a local server) is a section in the same file, named for its host, with its keys under it. Settings › Accounts adds one too.

```toml
["ai-gateway.vercel.sh"]
label = "Vercel"
api = ["messages", "responses"]

["ai-gateway.vercel.sh".keys.pass]
key = "vck_…"
default = true

["ai-gateway.vercel.sh".keys.standard]
key = "vck_…"

["localhost:8080"]
url = "http://localhost:8080/v1"
api = "responses"
```

- **The section's name** is the host, with its port where it has one. A name with a dot or a port, or `localhost`, is an endpoint's, so mirage's own section names never clash with one.
- **`api`** is `"messages"`, `"responses"`, or a list of both. A run uses the first unless the model names another (`-m ai-gateway.vercel.sh/zai/glm-5.3@responses`).
- **`url`** is where requests go, as you'd give an SDK, with or without its `/v1`: one URL serves both APIs. It must be on the section's host, and a redirect to another host isn't followed, so its keys go nowhere else. Left out, it is `https://HOST`.
- **`label`** is what the app shows, and its lowercase form, spaces as hyphens, is a short name for the host (`Vercel` gives `vercel`) unless it is a provider's or a search's (`anthropic`, `openai`, `brave`, `serper`).
- **`auth`** is `"x-api-key"` or `"bearer"`, for an endpoint that takes the key only one way. Left out, each API sends it as its own clients do. The Responses API always takes a bearer token.
- **`body`** is a table of fields added to every request's body, for a gateway's own routing options: `body = { providerOptions = { gateway = { only = ["anthropic"] } } }` tells Vercel's gateway to send a model to Anthropic alone and never fall back to another provider. It is for the gateway's own fields: one of the API's own (`model`, `system`, `temperature` and the rest) is refused, so what mirage sends the model stays as it is. A run's log records it, so it holds no secret, and `mirage report` keeps runs with different bodies apart.
- **Its keys** are chosen as a provider's are: the one `--key vercel=standard` names, else the only one or the one marked `default = true`. An endpoint with no keys sends none.

An endpoint's models are named by its host and the endpoint's own model id: `-m ai-gateway.vercel.sh/zai/glm-5.3`, or `-m vercel/zai/glm-5.3`, which a log records by the host. Before a run's first sample, mirage reads the model's route: the endpoint's model list, which may say whose model it is (`owned_by`) and which reasoning levels it takes, and one small probe request with the run's settings and tools, plus a second that sends back any reasoning the first returned. An id that names a Claude or GPT model by its maker's spelling (`anthropic/claude-sonnet-5.5` is `claude-sonnet-5-5`; GPT ids as OpenAI writes them), with no `owned_by` saying otherwise, is that model: spoken to in its maker's API (Messages for Claude, Responses for GPT), its requests carry the maker's settings and it runs on the native profile, as on the maker's own API. Any other model's requests carry no provider's features (no thinking settings, betas, cache marks or OpenAI reasoning options) and it runs on the neutral profile, since its name says nothing mirage can trust about whose model answers; so does a known model whose route refused its maker's settings, unless `--profile native` or a level was asked, which fails the run instead. A probe the endpoint doesn't answer (a rate limit, an outage, the network) fails the run too, since it says nothing of what the route carries.

A run's log records the endpoint, its URL and the API in `provenance.subject`, and the id sent, the model it was read as and the probe's answer in `provenance.route` (with why, where the route refused its maker's settings); `mirage report` never pools runs spoken to in different APIs. Where the endpoint's gateway names the provider that answered each call, as Vercel's does, a sample lists them in its metadata's `served_by`; `mirage report` names a row more than one answered, and `--compare route` names each route's. To stop a gateway moving a model between providers during a run, pin its provider in the endpoint's `body`.

A judge on an endpoint (`--judge ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5`) is read the same way before a run's or an export's first verdict: where its id names its maker's model, one probe with a verdict's request, and its verdicts carry the maker's settings, recorded in `provenance.judge_route`. A route that refuses them judges with the plain request, or fails the run when `--judge-reasoning-level` was asked, and `mirage report` keeps the two apart.

A chat on an endpoint reads its route the same way, once, when it is made (`mirage chat new -m ai-gateway.vercel.sh/zai/glm-5.3`, with `@messages` or `@responses` to name the API, which the app's New chat asks as **Speak to it as**), and every turn runs on what that settled; its export records it in `provenance.route`. A model that settles on the neutral profile needs Brave as its live search, or a web recorded through Brave read offline: on another search the chat isn't made.
