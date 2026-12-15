# Inspect log fixtures

`basic.eval`, `basic.json`, `error.eval` and `chat-export.eval` were written by inspect_ai 0.3.297 itself (with its `mockllm` provider, no network), and `chat-export.eval` through the Python version of mirage's chat export. They hold only made-up text. The script that made them used the Python version, which the repo no longer has: see `crates/mirage-inspect/tests/fixtures/make_fixtures.py` at commit ca703cd.
