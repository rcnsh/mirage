---
title: "Commands"
description: "Every mirage command and what it does."
---

`mirage <command> --help` gives each command's options.

| Command | What it does |
|---|---|
| `new` / `check` | Create an environment / check it for missing or unreadable files, pages that contradict themselves and dates that don't fit |
| `record` / `preview` | Capture the real web for its seed queries (exits 1 when a search fails) / browse either web locally |
| `run` / `report` / `view` | Run models on both webs / summarize the latest run (`--compare route`: one model's routes side by side; `--compare prompt`: a row per prompt) / open Inspect View |
| `chat new` / `list` / `send` / `show` / `regenerate` / `export` / `rm` | Chat on an environment's web, fork turns onto both webs, judge the branches |
| `serve` | Run the gateway headless (the app runs it too) |
| `claude <connection>` / `codex <connection>` / `use <connection>` | Start Claude Code or Codex on a gateway connection / print a shell's variables for one |
| `gateway env` / `arm` / `disarm` / `status` | Point any command at the gateway; choose which connection or conversation gets which web |
| `mcp` | Operator tools over MCP: edit environments, attach them, read and promote conversations |
