# Chat fixtures

`chats/0a1b2c3d.json` is a chat file as mirage writes one (compact JSON, messages as Inspect's `model_dump` gives them), with a fork, a cancelled turn, an unanswered tool call and non-ASCII text, all neutral made-up strings. `a_saved_chat_loads_and_writes_back_byte_for_byte` in `../chat.rs` loads it and checks it writes back unchanged.
