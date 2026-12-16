# Chat fixtures

`chats/0a1b2c3d.json` was written by the Python version's chat tree, so the tests prove Rust reads chats made before the move and writes them back unchanged except for one key renamed since: `scenario` is saved as `environment` (`a_chat_written_by_the_python_loads_and_writes_back_unchanged` in `../chat.rs`). Everything else round-trips byte for byte.

The script that wrote it is [`python_chat.py` at ca703cd](https://github.com/rcnsh/mirage/blob/ca703cd/crates/mirage-chat/tests/fixtures/python_chat.py), the last commit with the Python version, on PR #9's branch ([how to fetch it](../../../../docs/rust-migration.md)). Its text (the question, the URL, the environment path) was later swapped for neutral strings by plain string replacement, which keeps Python's spacing and escaping.
