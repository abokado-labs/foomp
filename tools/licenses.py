#!/usr/bin/env python3
"""Writes LICENSES.txt: every library inside the app, with its licence text.

Run it from the app folder after changing dependencies: python3 tools/licenses.py
"""
import json, pathlib, subprocess, sys

found = {}
for target in ("aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"):
    meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version=1", "--locked", "--filter-platform", target]))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [p["id"] for p in meta["packages"] if p["name"] == "foomp"]
    seen = set(todo)
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            # Build and test tools are not part of the app.
            if dep["pkg"] not in seen and any(k["kind"] is None for k in dep["dep_kinds"]):
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    for i in seen:
        if not packages[i]["name"].startswith("foomp"):
            found[(packages[i]["name"], packages[i]["version"])] = packages[i]

out = ["Foomp contains the open source libraries below.\n",
       "File transfer and discovery come from LocalSend (https://github.com/localsend/localsend),",
       "used unmodified under the Apache License 2.0. Foomp is not made or endorsed by LocalSend.\n"]
texts, bare, kinds = {}, [], {}
for (name, version), p in sorted(found.items()):
    kinds.setdefault(p["license"] or "none stated", []).append(name)
    root = pathlib.Path(p["manifest_path"]).parent
    files = sorted(f for f in root.iterdir() if f.is_file() and f.name.lower().startswith(("license", "licence", "copying", "notice", "unlicense")))
    if not files:
        bare.append(f"{name} {version}: {p['license']} ({p['repository']})")
    for f in files:
        texts.setdefault(f.read_text(errors="replace").strip(), []).append(f"{name} {version} ({p['license']})")
if bare:
    out += ["These state their licence without including its text:", *bare, ""]
for text, users in texts.items():
    out += ["=" * 78, *dict.fromkeys(users), "-" * 78, text, ""]
pathlib.Path("LICENSES.txt").write_text("\n".join(out))
for kind, names in sorted(kinds.items(), key=lambda k: -len(k[1])):
    print(len(names), kind, "" if len(names) > 4 else names)
print("without text:", len(bare), file=sys.stderr)
