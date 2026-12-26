#!/usr/bin/env python3
"""Minimal PR impact bot wrapping `trace`'s MCP `compare_branches` tool.

Formats added/modified/removed symbols with risk levels and an optional
reviewer checklist. Posts to a GitHub PR only when `--post-github` is passed.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import urllib.request
from pathlib import Path


def call_trace(trace_bin: str, repo: Path, tool: str, args: dict) -> dict:
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "trace-pr-bot"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}},
    ]
    proc = subprocess.run(
        [trace_bin, "serve", str(repo)],
        input="\n".join(json.dumps(r) for r in reqs) + "\n",
        text=True,
        capture_output=True,
        check=True,
        timeout=60,
    )
    for line in proc.stdout.splitlines():
        msg = json.loads(line)
        if msg.get("id") == 2:
            if "error" in msg:
                raise RuntimeError(msg["error"].get("message", "RPC error"))
            text = msg["result"]["content"][0]["text"]
            return json.loads(text)
    raise RuntimeError(f"missing response for {tool}: {proc.stderr}")


def format_markdown(diff: dict, base: str, head: str, checklist: bool) -> str:
    lines = [
        f"### trace PR impact summary (`{base}` → `{head}`)",
        "",
        "| File | Added | Modified | Removed |",
        "| --- | --- | --- | --- |",
    ]
    high_risk = []
    files = diff.get("files", {})
    if not files:
        lines.append("| *(no symbol changes)* | — | — | — |")
    for fname, entry in sorted(files.items()):
        added = [s.get("name", "") for s in entry.get("added", [])]
        modified = []
        for s in entry.get("modified", []):
            name = s.get("name", "")
            risk = s.get("risk_level", "unknown")
            modified.append(f"`{name}` ({risk})")
            if risk in ("high", "critical"):
                high_risk.append((fname, name, risk))
        removed = [s.get("name", "") for s in entry.get("removed", [])]
        lines.append(
            f"| `{fname}` | {', '.join(f'`{a}`' for a in added) or '—'} | {', '.join(modified) or '—'} | {', '.join(f'`{r}`' for r in removed) or '—'} |"
        )
    if checklist:
        lines.extend(["", "#### Reviewer checklist"])
        if high_risk:
            for fname, name, risk in high_risk:
                lines.append(f"- [ ] Review **{risk}** risk change to `{name}` in `{fname}`")
        else:
            lines.append("- [ ] Confirm tests cover all modified symbols")
        lines.append("- [ ] Verify no unintended cross-module architectural violations")
    return "\n".join(lines) + "\n"


def post_github_comment(repo_slug: str, pr_number: str, token: str, body: str) -> None:
    url = f"https://api.github.com/repos/{repo_slug}/issues/{pr_number}/comments"
    req = urllib.request.Request(
        url,
        data=json.dumps({"body": body}).encode("utf-8"),
        headers={
            "Authorization": f"Bearer {token}",
            "Accept": "application/vnd.github+json",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        if resp.status >= 300:
            raise RuntimeError(f"GitHub API returned {resp.status}")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, default=Path("."))
    parser.add_argument("--trace-bin", default="trace")
    parser.add_argument("--base", default="main")
    parser.add_argument("--head", default="HEAD")
    parser.add_argument("--checklist", action="store_true")
    parser.add_argument("--post-github", action="store_true")
    args = parser.parse_args()

    diff = call_trace(args.trace_bin, args.repo, "compare_branches", {"base": args.base, "head": args.head})
    md = format_markdown(diff, args.base, args.head, args.checklist)
    print(md)

    if args.post_github:
        token = os.environ.get("GITHUB_TOKEN", "")
        slug = os.environ.get("GITHUB_REPOSITORY", "")
        pr = os.environ.get("PR_NUMBER", "")
        if not (token and slug and pr):
            print("error: GITHUB_TOKEN, GITHUB_REPOSITORY, and PR_NUMBER required for --post-github", file=sys.stderr)
            return 2
        post_github_comment(slug, pr, token, md)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
