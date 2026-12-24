#!/usr/bin/env bash
# Benchmark discovery payload size and approximate token count on a small
# fixture repository WITH vs WITHOUT `get_task_context`.
#
# Usage:
#   ./scripts/bench_discovery.sh
#
# Requires `cargo` and `python3` (uses the local debug/release trace binary).
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

if [[ -x target/release/trace ]]; then
  TRACE_BIN="$ROOT_DIR/target/release/trace"
else
  cargo build --quiet --bin trace
  TRACE_BIN="$ROOT_DIR/target/debug/trace"
fi

FIXTURE="$(mktemp -d)"
trap 'rm -rf "$FIXTURE"' EXIT

mkdir -p "$FIXTURE/src/auth" "$FIXTURE/src/orders" "$FIXTURE/src/utils"
cat > "$FIXTURE/src/auth/tokens.rs" <<'EOF'
pub fn verify_token(token: &str) -> bool {
    let claims = parse_claims(token);
    check_expiry(claims)
}
pub fn parse_claims(token: &str) -> usize { token.len() }
fn check_expiry(len: usize) -> bool { len > 4 }
pub fn revoke_token(_token: &str) {}
EOF

cat > "$FIXTURE/src/auth/middleware.rs" <<'EOF'
use crate::auth::tokens::verify_token;
pub fn require_auth(header: &str) -> bool { verify_token(header) }
pub fn extract_bearer(raw: &str) -> &str { raw }
EOF

cat > "$FIXTURE/src/orders/service.rs" <<'EOF'
use crate::auth::middleware::require_auth;
pub fn create_order(header: &str) -> bool { require_auth(header) }
pub fn cancel_order(header: &str) -> bool { require_auth(header) }
pub fn list_orders() -> usize { 0 }
EOF

cat > "$FIXTURE/src/utils/format.rs" <<'EOF'
pub fn render_invoice() {}
pub fn format_currency() {}
pub fn encode_csv() {}
pub fn decode_base64() {}
pub fn generate_pdf() {}
EOF

cat > "$FIXTURE/.architectural-rules.json" <<'EOF'
{"rules":[{"id":"auth-boundary","target_path":"src/auth/**","forbidden_symbols":["raw_sql"],"severity":"error","message":"Keep DB queries out of auth"}]}
EOF

python3 - "$TRACE_BIN" "$FIXTURE" <<'PY'
import json, subprocess, sys

trace_bin, fixture = sys.argv[1], sys.argv[2]

def run_session(calls):
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "bench"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
    ]
    for i, (name, args) in enumerate(calls, start=2):
        reqs.append({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": {"name": name, "arguments": args}})
    payload = "\n".join(json.dumps(r) for r in reqs) + "\n"
    proc = subprocess.run([trace_bin, "serve", "--inline", fixture], input=payload, text=True, capture_output=True, check=True)
    total_chars = 0
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        msg = json.loads(line)
        if msg.get("id", 0) >= 2:
            text = msg["result"]["content"][0]["text"]
            total_chars += len(text)
    return len(calls), (total_chars + 3) // 4

tasks = [
    (
        "verify_token expiry change",
        [("get_task_context", {"task_description": "Update verify_token in src/auth/tokens.rs to reject expired claims"})],
        [
            ("find_symbol", {"query": "verify_token"}),
            ("find_callers", {"symbol": "verify_token"}),
            ("find_callees", {"symbol": "verify_token"}),
            ("find_importers", {"target": "src/auth/tokens.rs"}),
            ("find_impact", {"target": "verify_token", "depth": 3}),
            ("get_symbol_outline", {"path": "src/auth/tokens.rs"}),
            ("get_symbol_outline", {"path": "src/auth/middleware.rs"}),
        ],
    ),
    (
        "create_order auth check",
        [("get_task_context", {"task_description": "Modify create_order in src/orders/service.rs to check require_auth"})],
        [
            ("find_symbol", {"query": "create_order"}),
            ("find_symbol", {"query": "require_auth"}),
            ("find_callers", {"symbol": "require_auth"}),
            ("find_callees", {"symbol": "create_order"}),
            ("find_importers", {"target": "src/auth/middleware.rs"}),
            ("find_impact", {"target": "require_auth", "depth": 3}),
            ("get_symbol_outline", {"path": "src/orders/service.rs"}),
        ],
    ),
]

print(f"{'Task':<30} {'Mode':<22} {'Calls':>5} {'~Tokens':>8}")
print("-" * 69)
tot_with = [0, 0]
tot_without = [0, 0]
for label, with_calls, without_calls in tasks:
    wc, wt = run_session(with_calls)
    nc, nt = run_session(without_calls)
    tot_with[0] += wc; tot_with[1] += wt
    tot_without[0] += nc; tot_without[1] += nt
    print(f"{label:<30} {'with get_task_context':<22} {wc:>5} {wt:>8}")
    print(f"{label:<30} {'individual tools':<22} {nc:>5} {nt:>8}")

print("-" * 69)
pct = (1.0 - (tot_with[1] / tot_without[1])) * 100.0 if tot_without[1] else 0.0
print(f"{'TOTAL':<30} {'with get_task_context':<22} {tot_with[0]:>5} {tot_with[1]:>8}")
print(f"{'TOTAL':<30} {'individual tools':<22} {tot_without[0]:>5} {tot_without[1]:>8}")
print(f"Savings: {tot_without[0] - tot_with[0]} fewer calls, ~{tot_without[1] - tot_with[1]} fewer tokens ({pct:.1f}% reduction)")
PY
