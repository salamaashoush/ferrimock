#!/usr/bin/env python3
"""Starting material for the fuzz targets, from the samples in the docs, the
examples and the tests. usage: fuzz-seeds.py [directory], fuzz/corpus by default"""
import hashlib
import pathlib
import re
import sys

root = pathlib.Path(__file__).resolve().parent.parent
to = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else root / "fuzz/corpus"
LARGEST = 4096


def put(target: str, text: str) -> None:
    if len(text) <= LARGEST:
        folder = to / target
        folder.mkdir(parents=True, exist_ok=True)
        (folder / hashlib.sha1(text.encode()).hexdigest()).write_text(text)


def sort(text: str) -> None:
    if re.search(r"^\s*openapi:", text, re.M):
        put("api_document", text)
    elif re.search(r"^\s*(mocks|machines|world):", text, re.M):
        put("mock_file", text)
    elif re.search(r'"(jsonrpc|query|messages)"', text):
        put("protocol_message", text)
    elif '"entries"' in text:
        put("recording", text)


def files(folder: str, pattern: str):
    return (f for f in (root / folder).rglob(pattern) if not {"target", "node_modules"} & set(f.parts))


for file in files("site/docs", "*.md"):
    for sample in re.findall(r"```(?:yaml|yml|json)[^\n]*\n(.*?)```", file.read_text(), re.S):
        sort(sample)
for file in files("crates", "*.rs"):
    for sample in re.findall(r'r#*"(.*?)"#*', file.read_text(), re.S):
        sort(sample)
for folder in ("examples", "crates"):
    for pattern in ("*.yaml", "*.har"):
        for file in files(folder, pattern):
            sort(file.read_text())
for message in (
    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"a","version":"1"}}}',
    '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"add","arguments":{"a":1,"b":[null,2.5]}}}',
    '[{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":"x","method":"tools/list"}]',
    '{"query":"query A($id: ID!) { user(id: $id) { ...F } } fragment F on User { id }","operationName":"A","variables":{"id":"1"}}',
    '{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}],"tools":[]}',
    '{"a":{"b":1},"list":[{"a":[1,2]}]}',
):
    put("protocol_message", message)
for folder in sorted(to.iterdir()):
    print(f"{folder.name}: {len(list(folder.iterdir()))}")
