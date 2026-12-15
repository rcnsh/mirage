"""Check that Inspect accepts logs mirage-inspect wrote. `tests/inspect.rs` runs it with `uv run --no-project --with inspect-ai==0.3.297`.

    python inspect_check.py log <file.eval> <expected.json>   # read header-only and full, compare
    python inspect_check.py view <log_dir> <file name>        # Inspect View lists and opens it

`expected.json` is what Rust wrote: status, task, samples (as JSON), and metric values. Every
field Rust wrote must come back from Inspect unchanged; Inspect may add its defaults.
"""

from __future__ import annotations

import json
import math
import socket
import subprocess
import sys
import time
import urllib.parse
import urllib.request

from inspect_ai.log import read_eval_log, read_eval_log_sample_summaries


def subset(expected, actual, at="$"):
    """Fail unless every value in `expected` is in `actual` (dicts may have more keys)."""
    if isinstance(expected, dict):
        assert isinstance(actual, dict), f"{at}: expected an object, got {actual!r}"
        for key, value in expected.items():
            assert key in actual, f"{at}.{key}: missing in Inspect's read"
            subset(value, actual[key], f"{at}.{key}")
    elif isinstance(expected, list):
        assert isinstance(actual, list) and len(actual) == len(expected), f"{at}: {actual!r} != {expected!r}"
        for i, (e, a) in enumerate(zip(expected, actual)):
            subset(e, a, f"{at}[{i}]")
    elif isinstance(expected, float) and math.isnan(expected):
        assert isinstance(actual, float) and math.isnan(actual), f"{at}: {actual!r} is not NaN"
    else:
        assert expected == actual, f"{at}: Inspect read {actual!r}, Rust wrote {expected!r}"


def check_log(path: str, expected_path: str) -> None:
    with open(expected_path) as f:
        expected = json.load(f)

    head = read_eval_log(path, header_only=True)
    assert head.samples is None
    assert head.status == expected["status"], (head.status, expected["status"])
    assert head.eval.task == expected["task"]

    log = read_eval_log(path)
    got = {(str(s.id), s.epoch): s.model_dump(mode="json", exclude_none=True) for s in log.samples}
    want = {(str(s["id"]), s["epoch"]): s for s in expected["samples"]}
    assert set(got) == set(want), (sorted(got), sorted(want))
    for key, sample in want.items():
        subset(sample, got[key], f"sample {key}")

    summaries = read_eval_log_sample_summaries(path)
    assert {(str(s.id), s.epoch) for s in summaries} == set(want)
    for s in summaries:
        assert s.completed and (s.error is not None) == (want[(str(s.id), s.epoch)].get("error") is not None)

    if expected.get("metrics"):
        values = {f"{score.name}/{name}": m.value for score in log.results.scores for name, m in score.metrics.items()}
        subset(expected["metrics"], values, "metrics")
        assert log.reductions, "reductions missing"

    dump = subprocess.run(["inspect", "log", "dump", path], capture_output=True, text=True, check=True)
    dumped = json.loads(dump.stdout)
    assert dumped["status"] == expected["status"] and len(dumped.get("samples") or []) == len(want)
    print(f"ok: {path} ({len(want)} samples, status {head.status}; header-only, full, summaries and `inspect log dump` agree)")


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def get(url: str) -> bytes:
    with urllib.request.urlopen(url, timeout=30) as response:
        return response.read()


def check_view(log_dir: str, name: str) -> None:
    port = free_port()
    base = f"http://127.0.0.1:{port}/api"
    server = subprocess.Popen(["inspect", "view", "--log-dir", log_dir, "--port", str(port)], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 60
        while True:  # wait for the server to accept connections
            try:
                listing = json.loads(get(f"{base}/logs"))
                break
            except OSError:
                assert server.poll() is None, server.stderr.read().decode()
                assert time.monotonic() < deadline, "inspect view did not start"
                time.sleep(0.2)
        names = [f["name"] for f in listing["files"]]
        assert any(n.endswith(name) for n in names), f"{name} not in the listing: {names}"
        entry = next(n for n in names if n.endswith(name))
        quoted = urllib.parse.quote(entry, safe="")
        headers = json.loads(get(f"{base}/log-headers?file={quoted}"))
        assert headers[0]["status"] == "success", headers
        log = json.loads(get(f"{base}/logs/{quoted}"))
        assert log["status"] == "success" and log["samples"], "the log endpoint returned no samples"
        head = json.loads(get(f"{base}/logs/{quoted}?header-only=0"))  # header only above 0 MB
        assert "samples" not in head or not head["samples"]
        size = int(get(f"{base}/log-size/{quoted}"))
        first = get(f"{base}/log-bytes/{quoted}?start=0&end=3")
        assert first == b"PK\x03\x04", first
        print(f"ok: inspect view on :{port} lists {entry} and serves it ({len(log['samples'])} samples, {size} bytes)")
    finally:
        server.terminate()
        server.wait(timeout=30)


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    {"log": check_log, "view": check_view}[command](*args)
