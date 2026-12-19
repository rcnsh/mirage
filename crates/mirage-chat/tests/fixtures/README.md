# Chat fixtures

`chats/0a1b2c3d.json` is a chat file as mirage writes one (Python's `json.dumps` spacing and escaping, messages as Inspect's `model_dump` gives them), with a fork, a cancelled turn, an unanswered tool call and non-ASCII text. `a_saved_chat_loads_and_writes_back_byte_for_byte` in `../chat.rs` loads it and checks it writes back unchanged.

It was first written by the Python version's chat tree ([`python_chat.py` at ca703cd](https://github.com/rcnsh/mirage/blob/ca703cd/crates/mirage-chat/tests/fixtures/python_chat.py)); its text was later swapped for neutral strings by plain string replacement, which keeps the spacing and escaping, and its `scenario` key renamed `environment`.
