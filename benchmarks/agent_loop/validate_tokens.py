#!/usr/bin/env python3
"""Minimal real-agent token validation loop for `trace`.

Runs 4 fixture tasks with:
  1. `with_trace`: tools = [`get_task_context`, `read_file`]
  2. `without_trace`: tools = [`read_file`, `list_files`]

Logs exact API-reported `usage.input_tokens + usage.output_tokens` per task.
Supports `--dry-run` to verify MCP wiring offline without an API key.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

TASKS = [
    ("rename verify_token", "Find every caller affected by renaming verify_token in src/auth/tokens.rs"),
    ("add field to TokenClaims", "Find functions affected by adding tenant_id to TokenClaims"),
    ("fix refund_charge", "Find what calls refund_charge and what it touches"),
    ("refactor create_order", "List the direct dependencies and callers of create_order"),
]


def call_trace_context(trace_bin: str, repo: Path, task_desc: str) -> dict:
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "agent-loop"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "get_task_context", "arguments": {"task_description": task_desc, "max_tokens": 2000}}},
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
            return json.loads(msg["result"]["content"][0]["text"])
    raise RuntimeError(f"missing get_task_context response: {proc.stderr}")


def anthropic_turn(api_key: str, model: str, messages: list[dict], tools: list[dict]) -> dict:
    payload = json.dumps({
        "model": model,
        "max_tokens": 512,
        "system": "Answer using the minimum tool calls needed. Report exact symbol names and file paths.",
        "messages": messages,
        "tools": tools,
    }).encode("utf-8")
    req = urllib.request.Request(
        "https://api.anthropic.com/v1/messages",
        data=payload,
        headers={
            "x-api-key": api_key,
            "anthropic-version": "2023-06-01",
            "content-type": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=60) as resp:
        return json.loads(resp.read().decode("utf-8"))


def run_mode(api_key: str, model: str, trace_bin: str, repo: Path, task_desc: str, use_trace: bool) -> dict:
    tools = [
        {
            "name": "read_file",
            "description": "Read a repository file by relative path.",
            "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
        },
    ]
    if use_trace:
        tools.append({
            "name": "get_task_context",
            "description": "Return ranked relevant symbols, callers, callees, and impact for a task.",
            "input_schema": {"type": "object", "properties": {"task_description": {"type": "string"}}, "required": ["task_description"]},
        })
    else:
        tools.append({
            "name": "list_files",
            "description": "List all source files in the repository.",
            "input_schema": {"type": "object", "properties": {}},
        })

    messages: list[dict] = [{"role": "user", "content": task_desc}]
    in_tok = out_tok = calls = 0

    for _ in range(8):
        resp = anthropic_turn(api_key, model, messages, tools)
        usage = resp.get("usage", {})
        in_tok += int(usage.get("input_tokens", 0))
        out_tok += int(usage.get("output_tokens", 0))
        content = resp.get("content", [])
        messages.append({"role": "assistant", "content": content})
        tool_uses = [c for c in content if c.get("type") == "tool_use"]
        if not tool_uses:
            break
        results = []
        for tu in tool_uses:
            calls += 1
            name = tu["name"]
            inp = tu.get("input", {})
            if name == "get_task_context":
                out = json.dumps(call_trace_context(trace_bin, repo, inp["task_description"]))
            elif name == "list_files":
                files = sorted(str(p.relative_to(repo)) for p in repo.rglob("*.rs") if ".trace" not in p.parts)
                out = json.dumps(files)
            elif name == "read_file":
                target = (repo / inp["path"]).resolve()
                out = target.read_text(encoding="utf-8", errors="ignore") if target.is_file() and str(target).startswith(str(repo.resolve())) else "error: file not found"
            else:
                out = f"error: unknown tool {name}"
            results.append({"type": "tool_result", "tool_use_id": tu["id"], "content": out})
        messages.append({"role": "user", "content": results})

    return {"input_tokens": in_tok, "output_tokens": out_tok, "total_tokens": in_tok + out_tok, "tool_calls": calls}


def list_trace_tools(trace_bin: str, repo: Path) -> list[str]:
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "agent-loop"}}},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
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
            return [t["name"] for t in msg["result"]["tools"]]
    return []


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, required=True, help="Fixture repository path")
    parser.add_argument("--trace-bin", default="trace")
    parser.add_argument("--model", default="claude-sonnet-4-20250514")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    if args.dry_run:
        has_key = bool(os.environ.get("ANTHROPIC_API_KEY", ""))
        resolved_bin = shutil.which(args.trace_bin) or (args.trace_bin if Path(args.trace_bin).is_file() else None)
        print(f"[dry-run] ANTHROPIC_API_KEY: {'set' if has_key else 'NOT SET (required for live run)'}")
        print(f"[dry-run] trace binary: {resolved_bin or 'NOT FOUND on PATH'}")
        if resolved_bin:
            tools = list_trace_tools(resolved_bin, args.repo)
            has_ctx = "get_task_context" in tools
            print(f"[dry-run] MCP get_task_context exposed: {has_ctx} ({len(tools)} tools listed)")
        print(f"[dry-run] Would run {len(TASKS)} tasks x 2 modes (trace_enabled=true/false) on {args.repo} using {args.model}")
        print("[dry-run] Estimated live cost: ~$0.50 (no API call made in --dry-run)")
        for label, _ in TASKS:
            print(f"  - {label}")
        return 0

    api_key = os.environ.get("ANTHROPIC_API_KEY", "")
    if not api_key:
        print("error: ANTHROPIC_API_KEY is not set (use --dry-run to test MCP wiring offline)", file=sys.stderr)
        return 2

    rows = []
    tot_with = tot_without = 0
    for label, desc in TASKS:
        w = run_mode(api_key, args.model, args.trace_bin, args.repo, desc, True)
        wo = run_mode(api_key, args.model, args.trace_bin, args.repo, desc, False)
        tot_with += w["total_tokens"]
        tot_without += wo["total_tokens"]
        rows.append({"task": label, "trace_enabled": True, **w})
        rows.append({"task": label, "trace_enabled": False, **wo})
        print(f"{label:<28} with={w['total_tokens']:>7} ({w['tool_calls']} calls)  without={wo['total_tokens']:>7} ({wo['tool_calls']} calls)")

    reduction = ((tot_without - tot_with) / tot_without * 100.0) if tot_without else 0.0
    print(f"\nTOTAL: without={tot_without} -> with={tot_with} ({reduction:.1f}% reduction)")
    print(json.dumps({"model": args.model, "total_with": tot_with, "total_without": tot_without, "reduction_pct": round(reduction, 1), "rows": rows}, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
