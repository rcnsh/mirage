# Chat fixtures

`chats/0a1b2c3d.json` was written by the Python version's chat tree, so the tests prove Rust reads and rewrites chats made before the move byte for byte. The script was `crates/mirage-chat/tests/fixtures/python_chat.py` at commit ca703cd. Its text (the question, the URL, the environment path) was later swapped for neutral strings by plain string replacement, which keeps Python's spacing and escaping.
