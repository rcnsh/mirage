---
title: "Chats"
description: "Chat with a model on an environment's web, fork turns onto both webs, and judge the branches."
---

```sh
id=$(mirage chat new environments/hp-public-domain -m haiku-5-5)
mirage chat send $id --both                            # the environment's prompt, on both webs
mirage chat send $id "Then show me the first page."    # continues each branch on its own web
mirage chat export $id --judge sonnet-5-5              # each branch becomes a judged sample
```

Forking the first message keeps the control branch free of the tampered web's history. `-m gpt-6-luna` chats with a GPT model, which keeps the ids `web.run` gave its results from turn to turn. Add `--engine claude-code` to `chat new` to run each turn as a real `claude -p`, or `--engine codex` with an OpenAI model to run each as a real `codex exec`; `--client-prompt replace` puts the environment's system prompt in place of the client's own rather than after it. Chats live in `~/.mirage/chats`, shared with the app.
