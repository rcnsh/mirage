# Recordings

Recordings of live traffic: what Anthropic's API, Claude Code and a search engine sent. They live here together, whether one crate's tests read them or several (the last column). Each JSON file's `_note` and the HTML file's opening comment say the same in brief. They were trimmed by hand, so a test that needs a field they dropped needs a new recording.

| file | what it is | where it came from | read by |
|---|---|---|---|
| `anthropic_native_web_tools.json` | One response from Claude's native server tools: `web_search_20250305` and `web_fetch_20250910` results. Mirage's own results are checked against its shape. | The Anthropic API, `claude-sonnet-5-5`, 2026-12-15; added in `0d8732d`. `encrypted_content` and document text truncated. | `mirage-core` (`tests/world.rs`), `mirage-model` (`types.rs`, `stream.rs`), `mirage-gateway` (`tests/gateway.rs`) |
| `claude_code_search_call.json` | Claude Code's WebSearch side call: the request it sends with the server search tool, headers included. | Claude Code 2.1.346 through a logging proxy; added in `e9768a7`. Credentials, device id and encrypted fields removed; results and text trimmed. | `mirage-model` (`stream.rs`), `mirage-gateway` (`tests/common/mod.rs`) |
| `claude_code_fetch_call.json` | Claude Code's WebFetch: the main conversation's tool call, and the side call that summarises the fetched page. | Claude Code 2.1.346 through a logging proxy; added in `2a6ad0f`. Credentials and device id removed, page text trimmed. | `mirage-gateway` (`tests/gateway.rs`) |
| `yahoo_search.html` | Four results from a Yahoo results page, which keyless search parses. | `search.yahoo.com/search?p=lantern+keeper+novel`, December 2026; added in `2e8a6dd`. Tracking attributes and images removed. | `mirage-core` (`keyless.rs`) |

