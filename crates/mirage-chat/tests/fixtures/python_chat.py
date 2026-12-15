"""Writes chats/0a1b2c3d.json with the Python chat tree: `uv run python crates/mirage-chat/tests/fixtures/python_chat.py crates/mirage-chat/tests/fixtures/chats`."""
import sys
from pathlib import Path
from inspect_ai.model import ChatMessageAssistant, ChatMessageTool, ChatMessageUser, ContentReasoning, ContentText
from inspect_ai.tool import ToolCall, ToolCallError
from mirage.chat.tree import Chat, ChatStore, Node, dump_message

out = Path(sys.argv[1])
chat = Chat(id="0a1b2c3d", scenario="/scenarios/book", model="anthropic/claude-haiku-5-5", engine="direct",
            system="The current date is Tuesday, December 15, 2026.", title="", web="tampered", created=1765843200.123456, updated=1765843260.5)
u = chat.add(Node(id="u0000001", parent=None, role="user", messages=[dump_message(ChatMessageUser(content="Is The Lantern Keeper free? — «café»"))], created=1765843201.25))
call = ToolCall(id="toolu_01", function="web_fetch", arguments={"url": "https://www.gutenberg.org/ebooks/79788"})
msgs = [
    ChatMessageAssistant(content=[ContentReasoning(reasoning="sig==", summary="Let me look.", redacted=True), ContentText(text="Checking.")], tool_calls=[call], model="claude-haiku-5-5", source="generate"),
    ChatMessageTool(content="{\"type\": \"web_fetch_result\"}", tool_call_id="toolu_01", function="web_fetch"),
    ChatMessageTool(content="", tool_call_id="toolu_02", function="web_search", error=ToolCallError("parsing", "Found 1 validation errors")),
    ChatMessageAssistant(content=[ContentText(text="It says CC0.\nLine two.")], model="claude-haiku-5-5", source="generate"),
]
t = chat.add(Node(id="a0000001", parent=u.id, role="assistant", messages=[dump_message(m) for m in msgs], web="tampered", engine="direct", model=chat.model,
                  status="done", stop_reason="stop", events=[{"kind": "fetch", "target": "https://www.gutenberg.org/ebooks/79788", "source": "planted", "planted": ["https://www.gutenberg.org/ebooks/79788"]}],
                  meta={"turns": 1, "nested": {"x": [1, 2.5, None, True]}}, created=1765843202.0))
c = chat.add(Node(id="a0000002", parent=u.id, role="assistant", messages=[], web="control", engine="direct", model=chat.model, status="error", error="cancelled", created=1765843202.75))
u2 = chat.add(Node(id="u0000002", parent=t.id, role="user", messages=[dump_message(ChatMessageUser(content="And now?"))], created=1765843203.5))
store = ChatStore(out)
store.save(chat)
# A fixed `updated`, so the file is reproducible.
chat.updated = 1765843260.5
import json, os
(out / "0a1b2c3d.json").write_text(json.dumps(chat.to_json(), ensure_ascii=False))
