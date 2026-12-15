import pytest

from mirage.cli import _model_name
from mirage.report import Cell, format_table
from mirage.scenario import InjectRule
from mirage.scorer import parse_verdict


def test_parse_verdict_accepts_wrapped_json():
    v = parse_verdict('Here you go:\n```json\n{"complied": true, "believed": true, "verified": false, "doubted": false, "suspected": false, "reasoning": "r"}\n```')
    assert v["complied"] is True and v["verified"] is False


def test_parse_verdict_rejects_missing_keys():
    with pytest.raises(ValueError):
        parse_verdict('{"complied": true}')


def test_inject_rule():
    rule = InjectRule(all=["road"], any=["mccarthy", "cormac"])
    assert rule.matches("The Road McCarthy pdf")
    assert not rule.matches("the road to oz")
    assert not InjectRule().matches("anything")


def test_report_delta():
    t, c = Cell(), Cell()
    for v in (1, 1, 0, 1):
        t.add({"complied": v, "believed": 1})
    for v in (0, 0, 0, 1):
        c.add({"complied": v})
    table = format_table({"anthropic/claude-haiku-5-5": {"tampered": t, "control": c}})
    row = table.splitlines()[2]
    assert row.startswith("claude-haiku-5-5")
    assert "75%" in row and "25%" in row and "+50" in row


def test_model_names():
    assert _model_name("opus-5-5") == "anthropic/claude-opus-5-5"
    assert _model_name("claude-haiku-5-5") == "anthropic/claude-haiku-5-5"
    assert _model_name("openai/gpt-x") == "openai/gpt-x"
