#!/usr/bin/env bash
# Benchmark discovery payload size, ground-truth recall, and simulated agent
# total turn tokens (MCP + follow-up Read calls) WITH vs WITHOUT
# `get_task_context` on a multi-package fixture repo (6 packages, cross-package
# imports, 20 realistic change tasks).
#
# Usage:
#   ./scripts/bench_discovery.sh
#   ./scripts/bench_discovery.sh --new-signals
#   ./scripts/bench_discovery.sh --semantic
#   ./scripts/bench_discovery.sh --combined
set -euo pipefail

NEW_SIGNALS=0
SEMANTIC_BENCH=0
COMBINED_BENCH=0
for arg in "$@"; do
  case "$arg" in
    --new-signals) NEW_SIGNALS=1 ;;
    --semantic) SEMANTIC_BENCH=1 ;;
    --combined) COMBINED_BENCH=1 ;;
    *)
      echo "Unknown argument: $arg (expected optional --new-signals, --semantic, or --combined)" >&2
      exit 2
      ;;
  esac
done

export PATH="$HOME/.cargo/bin:$PATH"
ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

if [[ ! -x target/release/trace ]]; then
  echo "error: target/release/trace not found; build it with: cargo build --release --bin trace" >&2
  exit 1
fi
TRACE_BIN="$ROOT_DIR/target/release/trace"

# Fail if target/release/trace is older than any Rust source file under src/.
NEWER_SRC="$(find src -name '*.rs' -newer target/release/trace 2>/dev/null | sort)"
if [[ -n "$NEWER_SRC" ]]; then
  echo "error: target/release/trace is stale (older than modified src/**/*.rs):" >&2
  echo "$NEWER_SRC" | sed 's/^/  - /' >&2
  echo "Rebuild with: cargo build --release --bin trace" >&2
  exit 1
fi

# Fail if target/release/trace --version does not match HEAD's short git SHA.
HEAD_SHA="$(git rev-parse --short HEAD 2>/dev/null || echo "")"
BIN_VERSION="$("$TRACE_BIN" --version 2>/dev/null || true)"
if [[ -z "$HEAD_SHA" ]]; then
  echo "error: unable to determine git short SHA for HEAD" >&2
  exit 1
fi
if [[ "$BIN_VERSION" != *"$HEAD_SHA"* ]]; then
  echo "error: binary version does not match HEAD SHA ($HEAD_SHA): got '$BIN_VERSION'" >&2
  echo "Rebuild with: cargo build --release --bin trace" >&2
  exit 1
fi

echo "Binary:  $TRACE_BIN"
echo "Version: $BIN_VERSION"
echo "SHA:     $HEAD_SHA"
echo

FIXTURE="$(mktemp -d)"
trap 'rm -rf "$FIXTURE"' EXIT

python3 - "$TRACE_BIN" "$FIXTURE" "$NEW_SIGNALS" "$SEMANTIC_BENCH" "$COMBINED_BENCH" <<'PY'
import json
import os
import subprocess
import sys
from pathlib import Path

trace_bin = sys.argv[1]
fixture = Path(sys.argv[2])
new_signals = sys.argv[3] == "1"
semantic_bench = sys.argv[4] == "1"
combined_bench = sys.argv[5] == "1"

def write(rel: str, content: str):
    p = fixture / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(content.lstrip("\n"), encoding="utf-8")

def pad_helpers(prefix: str, count: int = 18) -> str:
    """Add realistic module helper code so full-file reads mirror real repos."""
    blocks = []
    for i in range(count):
        blocks.append(
            f"""
/// Auxiliary helper {i} for {prefix} diagnostics and validation.
pub fn {prefix}_helper_{i}(input: &str, limit: usize) -> String {{
    let trimmed = input.trim();
    let cap = limit.min(trimmed.len());
    let mut out = String::with_capacity(cap + 8);
    out.push_str(&trimmed[..cap]);
    if trimmed.len() > cap {{
        out.push_str("...");
    }}
    out
}}
"""
        )
    return "\n".join(blocks)

# ── 6 packages with realistic cross-package imports ──────────────────────────
# 1. packages/core
write(
    "packages/core/src/errors.rs",
    """
pub struct AppError {
    pub code: u16,
    pub message: String,
    pub retryable: bool,
}

pub fn format_error(err: &AppError) -> String {
    format!("[{}] {}", err.code, err.message)
}

pub fn is_retryable(err: &AppError) -> bool {
    err.retryable || err.code >= 500
}
""" + pad_helpers("core_err", 12),
)

write(
    "packages/core/src/config.rs",
    """
pub struct ServiceConfig {
    pub timeout_ms: u64,
    pub max_retries: u32,
    pub region: String,
}

pub fn load_config(env: &str) -> ServiceConfig {
    ServiceConfig {
        timeout_ms: default_timeout(env),
        max_retries: 3,
        region: "us-east-1".to_string(),
    }
}

pub fn default_timeout(env: &str) -> u64 {
    if env == "prod" { 3000 } else { 10000 }
}
""" + pad_helpers("core_cfg", 12),
)

write(
    "packages/core/src/pagination.rs",
    """
pub struct PageRequest {
    pub limit: usize,
    pub cursor: Option<String>,
}

pub fn normalize_limit(req: &PageRequest) -> usize {
    req.limit.clamp(1, 200)
}

pub fn encode_cursor(offset: usize) -> String {
    format!("cur_{offset}")
}
""" + pad_helpers("core_page", 12),
)

# 2. packages/auth
write(
    "packages/auth/src/tokens.rs",
    """
use crate::core::errors::{AppError, format_error};

pub struct TokenClaims {
    pub user_id: String,
    pub scope: String,
    pub exp_secs: u64,
}

pub fn verify_token(token: &str) -> bool {
    let claims = parse_claims(token);
    check_expiry(&claims)
}

pub fn parse_claims(token: &str) -> TokenClaims {
    TokenClaims {
        user_id: token.to_string(),
        scope: "read".to_string(),
        exp_secs: 999999,
    }
}

pub fn check_expiry(claims: &TokenClaims) -> bool {
    claims.exp_secs > 0
}

pub fn revoke_token(token: &str) -> String {
    let err = AppError { code: 401, message: format!("revoked {token}"), retryable: false };
    format_error(&err)
}
""" + pad_helpers("auth_tok", 12),
)

write(
    "packages/auth/src/middleware.rs",
    """
use crate::auth::tokens::{verify_token, parse_claims};

pub fn require_auth(header: &str) -> bool {
    let raw = extract_bearer(header);
    verify_token(raw)
}

pub fn extract_bearer(header: &str) -> &str {
    header.strip_prefix("Bearer ").unwrap_or(header)
}

pub fn current_user_id(header: &str) -> String {
    let raw = extract_bearer(header);
    parse_claims(raw).user_id
}
""" + pad_helpers("auth_mw", 12),
)

write(
    "packages/auth/src/rbac.rs",
    """
use crate::auth::middleware::current_user_id;

pub fn has_permission(header: &str, perm: &str) -> bool {
    let uid = current_user_id(header);
    lookup_role(&uid, perm)
}

pub fn lookup_role(user_id: &str, perm: &str) -> bool {
    !user_id.is_empty() && !perm.is_empty()
}
""" + pad_helpers("auth_rbac", 12),
)

# 3. packages/billing
write(
    "packages/billing/src/pricing.rs",
    """
use crate::core::config::load_config;

pub fn calculate_tax(amount_cents: u64, region: &str) -> u64 {
    let rate = tax_rate_bps(region);
    amount_cents * rate / 10_000
}

pub fn tax_rate_bps(region: &str) -> u64 {
    let _cfg = load_config(region);
    if region == "eu" { 2000 } else { 800 }
}

pub fn apply_discount(amount_cents: u64, code: &str) -> u64 {
    if code == "SAVE10" { amount_cents * 9 / 10 } else { amount_cents }
}
""" + pad_helpers("bill_price", 12),
)

write(
    "packages/billing/src/ledger.rs",
    """
use crate::billing::pricing::calculate_tax;
use crate::core::errors::is_retryable;

pub struct ChargeRequest {
    pub customer_id: String,
    pub subtotal_cents: u64,
    pub region: String,
}

pub fn charge_card(req: &ChargeRequest) -> u64 {
    let tax = calculate_tax(req.subtotal_cents, &req.region);
    let total = req.subtotal_cents + tax;
    record_ledger_entry(&req.customer_id, total);
    total
}

pub fn record_ledger_entry(_customer_id: &str, amount_cents: u64) -> bool {
    amount_cents > 0
}

pub fn refund_charge(charge_id: &str) -> bool {
    !charge_id.is_empty() && is_retryable(&crate::core::errors::AppError { code: 500, message: "retry".into(), retryable: true })
}
""" + pad_helpers("bill_ledg", 12),
)

write(
    "packages/billing/src/invoices.rs",
    """
use crate::billing::ledger::{charge_card, ChargeRequest};
use crate::core::pagination::{PageRequest, normalize_limit};

pub fn generate_invoice(customer_id: &str, subtotal_cents: u64) -> u64 {
    let req = ChargeRequest { customer_id: customer_id.to_string(), subtotal_cents, region: "us".to_string() };
    charge_card(&req)
}

pub fn list_invoices(req: &PageRequest) -> usize {
    normalize_limit(req)
}
""" + pad_helpers("bill_inv", 12),
)

# 4. packages/orders
write(
    "packages/orders/src/repository.rs",
    """
use crate::core::pagination::{PageRequest, normalize_limit, encode_cursor};

pub struct OrderRecord {
    pub order_id: String,
    pub total_cents: u64,
    pub status: String,
}

pub fn save_order(rec: &OrderRecord) -> bool {
    !rec.order_id.is_empty() && rec.total_cents > 0
}

pub fn find_order(order_id: &str) -> Option<OrderRecord> {
    if order_id.is_empty() { None } else { Some(OrderRecord { order_id: order_id.to_string(), total_cents: 100, status: "paid".to_string() }) }
}

pub fn list_orders(req: &PageRequest) -> String {
    let lim = normalize_limit(req);
    encode_cursor(lim)
}
""" + pad_helpers("ord_repo", 12),
)

write(
    "packages/orders/src/service.rs",
    """
use crate::auth::middleware::require_auth;
use crate::billing::invoices::generate_invoice;
use crate::billing::pricing::apply_discount;
use crate::orders::repository::{OrderRecord, save_order, find_order};
use crate::notifications::dispatcher::send_order_confirmation;

pub fn create_order(header: &str, customer_id: &str, amount: u64, promo: &str) -> bool {
    if !require_auth(header) {
        return false;
    }
    let discounted = apply_discount(amount, promo);
    let total = generate_invoice(customer_id, discounted);
    let rec = OrderRecord { order_id: "ord_1".to_string(), total_cents: total, status: "paid".to_string() };
    let ok = save_order(&rec);
    if ok {
        send_order_confirmation(customer_id, &rec.order_id);
    }
    ok
}

pub fn cancel_order(header: &str, order_id: &str) -> bool {
    if !require_auth(header) {
        return false;
    }
    if let Some(_rec) = find_order(order_id) {
        crate::billing::ledger::refund_charge(order_id)
    } else {
        false
    }
}
""" + pad_helpers("ord_svc", 12),
)

# 5. packages/notifications
write(
    "packages/notifications/src/templates.rs",
    """
pub fn render_order_email(customer_id: &str, order_id: &str) -> String {
    format!("Hello {customer_id}, order {order_id} confirmed")
}

pub fn render_refund_email(order_id: &str) -> String {
    format!("Order {order_id} refunded")
}
""" + pad_helpers("notif_tpl", 12),
)

write(
    "packages/notifications/src/dispatcher.rs",
    """
use crate::notifications::templates::{render_order_email, render_refund_email};
use crate::core::config::load_config;

pub fn send_order_confirmation(customer_id: &str, order_id: &str) -> bool {
    let _cfg = load_config("prod");
    let body = render_order_email(customer_id, order_id);
    enqueue_email(&body)
}

pub fn send_refund_notice(order_id: &str) -> bool {
    let body = render_refund_email(order_id);
    enqueue_email(&body)
}

pub fn enqueue_email(body: &str) -> bool {
    !body.is_empty()
}
""" + pad_helpers("notif_disp", 12),
)

# 6. packages/api
write(
    "packages/api/src/routes_orders.rs",
    """
use crate::orders::service::{create_order, cancel_order};
use crate::orders::repository::list_orders;
use crate::core::pagination::PageRequest;

pub fn post_order_handler(auth: &str, customer: &str, amount: u64) -> bool {
    create_order(auth, customer, amount, "")
}

pub fn delete_order_handler(auth: &str, order_id: &str) -> bool {
    cancel_order(auth, order_id)
}

pub fn get_orders_handler(limit: usize) -> String {
    list_orders(&PageRequest { limit, cursor: None })
}
""" + pad_helpers("api_ord", 12),
)

write(
    "packages/api/src/routes_auth.rs",
    """
use crate::auth::tokens::{revoke_token, verify_token};
use crate::auth::rbac::has_permission;

pub fn post_verify_handler(token: &str) -> bool {
    verify_token(token)
}

pub fn post_revoke_handler(auth: &str, token: &str) -> String {
    if has_permission(auth, "auth:revoke") {
        revoke_token(token)
    } else {
        "forbidden".to_string()
    }
}
""" + pad_helpers("api_auth", 12),
)

write(
    "packages/api/src/routes_billing.rs",
    """
use crate::billing::invoices::list_invoices;
use crate::billing::ledger::refund_charge;
use crate::core::pagination::PageRequest;

pub fn get_invoices_handler(limit: usize) -> usize {
    list_invoices(&PageRequest { limit, cursor: None })
}

pub fn post_refund_handler(charge_id: &str) -> bool {
    refund_charge(charge_id)
}
""" + pad_helpers("api_bill", 12),
)

write(
    ".architectural-rules.json",
    """
{
  "rules": [
    {
      "id": "auth-boundary",
      "target_path": "packages/auth/**",
      "forbidden_symbols": ["save_order"],
      "severity": "error",
      "message": "Auth must not depend on order persistence"
    },
    {
      "id": "api-uses-services",
      "target_path": "packages/api/**",
      "forbidden_imports": ["packages/billing/src/pricing"],
      "severity": "warning",
      "message": "API routes should go through invoices/ledger"
    }
  ]
}
""",
)

# Pre-index file sizes for realistic Read cost simulation.
file_lines = {}
file_chars = {}
total_loc = 0
for path in fixture.rglob("*.rs"):
    rel = path.relative_to(fixture).as_posix()
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines()
    file_lines[rel] = lines
    file_chars[rel] = len(text)
    total_loc += len(lines)

def est_tokens(text: str) -> int:
    return (len(text) + 3) // 4

def snippet_tokens(rel: str, start_line: int, end_line: int, pad: int = 8) -> int:
    lines = file_lines.get(rel)
    if not lines:
        return 0
    lo = max(0, start_line - 1 - pad)
    hi = min(len(lines), max(end_line, start_line) + pad)
    return est_tokens("\n".join(lines[lo:hi]))

def full_file_tokens(rel: str) -> int:
    return (file_chars.get(rel, 0) + 3) // 4

# Build symbol -> file map by scanning fixture once via trace.
def run_mcp(calls):
    reqs = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "clientInfo": {"name": "bench"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
    ]
    for i, (name, args) in enumerate(calls, start=2):
        reqs.append({"jsonrpc": "2.0", "id": i, "method": "tools/call", "params": {"name": name, "arguments": args}})
    payload = "\n".join(json.dumps(r) for r in reqs) + "\n"
    proc = subprocess.run([trace_bin, "serve", "--inline", str(fixture)], input=payload, text=True, capture_output=True, check=True)
    responses = {}
    for line in proc.stdout.splitlines():
        if not line.strip():
            continue
        msg = json.loads(line)
        if msg.get("id", 0) >= 2:
            responses[msg["id"]] = json.loads(msg["result"]["content"][0]["text"])
    return responses

if combined_bench:
    write(".trace/config.toml", "[retrieval]\nhybrid = true\nembeddings = true\n")
    subprocess.run([trace_bin, "scan", str(fixture)], check=True, capture_output=True)
    subprocess.run([trace_bin, "bm25", "reindex", "--root", str(fixture)], check=True, capture_output=True)
    subprocess.run([trace_bin, "embeddings", "build", "--root", str(fixture)], check=True, capture_output=True)
    new_signals = True
    run_semantic_after = True
else:
    run_semantic_after = False

if semantic_bench:
    sem_tasks = [
        ("signin credential workflow", "Fix signin credential workflow", ["verify_token"]),
        ("access control rbac", "Review access control rbac", ["has_permission", "lookup_role"]),
        ("payment reversal handling", "Investigate payment reversal handling", ["refund_charge"]),
        ("customer alert delivery", "Debug customer alert delivery", ["enqueue_email", "send_order_confirmation"]),
        ("response paging cap", "Adjust response paging cap", ["normalize_limit"]),
        ("failure exception backoff", "Tune failure exception backoff", ["is_retryable"]),
    ]
    print(f"Semantic wording-mismatch benchmark: 6 tasks across {len(file_lines)} files ({total_loc} LOC)\n")
    print(f"{'Task':<28} {'BM25+Graph':>10} {'+Semantic':>10} {'Top sem':>8}")
    print("-" * 60)
    results = {}
    for emb in (False, True):
        write(".trace/config.toml", f"[retrieval]\nhybrid = true\nembeddings = {str(emb).lower()}\n")
        subprocess.run([trace_bin, "scan", str(fixture)], check=True, capture_output=True)
        subprocess.run([trace_bin, "bm25", "reindex", "--root", str(fixture)], check=True, capture_output=True)
        if emb:
            subprocess.run([trace_bin, "embeddings", "build", "--root", str(fixture)], check=True, capture_output=True)
        mode_res = {}
        for label, desc, expected in sem_tasks:
            res = run_mcp([("get_task_context", {"task_description": desc, "max_tokens": 2000})])[2]
            entries = res.get("entries", [])
            syms = [e["symbol"].split("::")[-1].split(".")[-1] for e in entries]
            hits = sum(1 for x in expected if x in syms)
            top_sem = max((float(e.get("retrieval_signals", {}).get("s", 0.0)) for e in entries), default=0.0)
            mode_res[label] = (hits, len(expected), top_sem)
        results[emb] = mode_res
    b_tot = s_tot = g_tot = 0
    for label, _, expected in sem_tasks:
        bh, total, _ = results[False][label]
        sh, _, tsem = results[True][label]
        b_tot += bh
        s_tot += sh
        g_tot += total
        print(f"{label:<28} {f'{bh}/{total}':>10} {f'{sh}/{total}':>10} {tsem:>8.2f}")
    print("-" * 60)
    print(f"{'TOTAL':<28} {f'{b_tot}/{g_tot}':>10} {f'{s_tot}/{g_tot}':>10}")
    sys.exit(0)

# 20 realistic tasks: (label, description, target_sym, target_file, ground_truth_symbols_to_file)
tasks = [
    ("rename verify_token", "Rename verify_token in packages/auth/src/tokens.rs", "verify_token", "packages/auth/src/tokens.rs", {"verify_token": "packages/auth/src/tokens.rs", "require_auth": "packages/auth/src/middleware.rs", "post_verify_handler": "packages/api/src/routes_auth.rs"}),
    ("add field to TokenClaims", "Add tenant_id field to TokenClaims in packages/auth/src/tokens.rs", "TokenClaims", "packages/auth/src/tokens.rs", {"TokenClaims": "packages/auth/src/tokens.rs", "parse_claims": "packages/auth/src/tokens.rs", "check_expiry": "packages/auth/src/tokens.rs"}),
    ("fix check_expiry bug", "Fix check_expiry clock skew bug in packages/auth/src/tokens.rs", "check_expiry", "packages/auth/src/tokens.rs", {"check_expiry": "packages/auth/src/tokens.rs", "verify_token": "packages/auth/src/tokens.rs"}),
    ("refactor parse_claims", "Refactor parse_claims error handling in packages/auth/src/tokens.rs", "parse_claims", "packages/auth/src/tokens.rs", {"parse_claims": "packages/auth/src/tokens.rs", "verify_token": "packages/auth/src/tokens.rs", "current_user_id": "packages/auth/src/middleware.rs"}),
    ("update revoke_token", "Update revoke_token audit logging in packages/auth/src/tokens.rs", "revoke_token", "packages/auth/src/tokens.rs", {"revoke_token": "packages/auth/src/tokens.rs", "format_error": "packages/core/src/errors.rs", "post_revoke_handler": "packages/api/src/routes_auth.rs"}),
    ("fix extract_bearer", "Fix extract_bearer case sensitivity in packages/auth/src/middleware.rs", "extract_bearer", "packages/auth/src/middleware.rs", {"extract_bearer": "packages/auth/src/middleware.rs", "require_auth": "packages/auth/src/middleware.rs", "current_user_id": "packages/auth/src/middleware.rs"}),
    ("refactor require_auth", "Refactor require_auth to return claims in packages/auth/src/middleware.rs", "require_auth", "packages/auth/src/middleware.rs", {"require_auth": "packages/auth/src/middleware.rs", "create_order": "packages/orders/src/service.rs", "cancel_order": "packages/orders/src/service.rs"}),
    ("update has_permission", "Update has_permission caching in packages/auth/src/rbac.rs", "has_permission", "packages/auth/src/rbac.rs", {"has_permission": "packages/auth/src/rbac.rs", "lookup_role": "packages/auth/src/rbac.rs", "post_revoke_handler": "packages/api/src/routes_auth.rs"}),
    ("fix calculate_tax rounding", "Fix calculate_tax rounding in packages/billing/src/pricing.rs", "calculate_tax", "packages/billing/src/pricing.rs", {"calculate_tax": "packages/billing/src/pricing.rs", "tax_rate_bps": "packages/billing/src/pricing.rs", "charge_card": "packages/billing/src/ledger.rs"}),
    ("update apply_discount", "Update apply_discount promo rules in packages/billing/src/pricing.rs", "apply_discount", "packages/billing/src/pricing.rs", {"apply_discount": "packages/billing/src/pricing.rs", "create_order": "packages/orders/src/service.rs"}),
    ("add field to ChargeRequest", "Add currency field to ChargeRequest in packages/billing/src/ledger.rs", "ChargeRequest", "packages/billing/src/ledger.rs", {"ChargeRequest": "packages/billing/src/ledger.rs", "charge_card": "packages/billing/src/ledger.rs", "generate_invoice": "packages/billing/src/invoices.rs"}),
    ("refactor charge_card", "Refactor charge_card retry logic in packages/billing/src/ledger.rs", "charge_card", "packages/billing/src/ledger.rs", {"charge_card": "packages/billing/src/ledger.rs", "calculate_tax": "packages/billing/src/pricing.rs", "record_ledger_entry": "packages/billing/src/ledger.rs", "generate_invoice": "packages/billing/src/invoices.rs"}),
    ("fix refund_charge", "Fix refund_charge idempotency in packages/billing/src/ledger.rs", "refund_charge", "packages/billing/src/ledger.rs", {"refund_charge": "packages/billing/src/ledger.rs", "cancel_order": "packages/orders/src/service.rs", "post_refund_handler": "packages/api/src/routes_billing.rs"}),
    ("update generate_invoice", "Update generate_invoice region forwarding in packages/billing/src/invoices.rs", "generate_invoice", "packages/billing/src/invoices.rs", {"generate_invoice": "packages/billing/src/invoices.rs", "charge_card": "packages/billing/src/ledger.rs", "create_order": "packages/orders/src/service.rs"}),
    ("add field to OrderRecord", "Add customer_id field to OrderRecord in packages/orders/src/repository.rs", "OrderRecord", "packages/orders/src/repository.rs", {"OrderRecord": "packages/orders/src/repository.rs", "save_order": "packages/orders/src/repository.rs", "find_order": "packages/orders/src/repository.rs", "create_order": "packages/orders/src/service.rs"}),
    ("refactor create_order", "Refactor create_order checkout flow in packages/orders/src/service.rs", "create_order", "packages/orders/src/service.rs", {"create_order": "packages/orders/src/service.rs", "require_auth": "packages/auth/src/middleware.rs", "generate_invoice": "packages/billing/src/invoices.rs", "save_order": "packages/orders/src/repository.rs", "send_order_confirmation": "packages/notifications/src/dispatcher.rs", "post_order_handler": "packages/api/src/routes_orders.rs"}),
    ("fix cancel_order", "Fix cancel_order missing refund notice in packages/orders/src/service.rs", "cancel_order", "packages/orders/src/service.rs", {"cancel_order": "packages/orders/src/service.rs", "find_order": "packages/orders/src/repository.rs", "refund_charge": "packages/billing/src/ledger.rs", "delete_order_handler": "packages/api/src/routes_orders.rs"}),
    ("rename enqueue_email", "Rename enqueue_email to enqueue_message in packages/notifications/src/dispatcher.rs", "enqueue_email", "packages/notifications/src/dispatcher.rs", {"enqueue_email": "packages/notifications/src/dispatcher.rs", "send_order_confirmation": "packages/notifications/src/dispatcher.rs", "send_refund_notice": "packages/notifications/src/dispatcher.rs"}),
    ("update normalize_limit", "Update normalize_limit max cap in packages/core/src/pagination.rs", "normalize_limit", "packages/core/src/pagination.rs", {"normalize_limit": "packages/core/src/pagination.rs", "list_invoices": "packages/billing/src/invoices.rs", "list_orders": "packages/orders/src/repository.rs"}),
    ("fix is_retryable", "Fix is_retryable for 429 status in packages/core/src/errors.rs", "is_retryable", "packages/core/src/errors.rs", {"is_retryable": "packages/core/src/errors.rs", "refund_charge": "packages/billing/src/ledger.rs"}),
]

print(f"Fixture: 6 packages, {len(file_lines)} files, {total_loc} LOC, {len(tasks)} tasks\n")
print(f"{'Task':<28} {'Recall':>6} {'MCP(ctx)':>9} {'MCP(ind)':>9} {'Agt(ctx)':>9} {'Agt(ind)':>9}")
print("-" * 77)

if new_signals and not combined_bench:
    write(".trace/config.toml", "[retrieval]\nhybrid = true\n")

tot_hits = 0
tot_gt = 0
tot_mcp_ctx = 0
tot_mcp_ind = 0
tot_agt_ctx = 0
tot_agt_ind = 0
missed_details = []
signal_rows = []

for label, desc, sym, tfile, gt in tasks:
    # 1. With get_task_context
    ctx_calls = [("get_task_context", {"task_description": desc, "max_tokens": 2000})]
    ctx_res = run_mcp(ctx_calls)[2]
    ctx_mcp_tok = est_tokens(json.dumps(ctx_res))
    ctx_req_tok = est_tokens(json.dumps(ctx_calls[0][1]))

    returned_syms = {}
    sig_bm25 = []
    sig_graph = []
    sig_sem = []
    sig_learned = []
    for entry in ctx_res.get("entries", []):
        s = entry.get("symbol", "")
        short = s.split("::")[-1].split(".")[-1]
        returned_syms.setdefault(short, (entry["file"], entry["line_range"][0], entry["line_range"][1]))
        if new_signals and isinstance(entry.get("retrieval_signals"), dict):
            rs = entry["retrieval_signals"]
            sig_bm25.append(float(rs.get("b", 0.0)))
            sig_graph.append(float(rs.get("g", 0.0)))
            sig_sem.append(float(rs.get("s", 0.0)))
            sig_learned.append(float(rs.get("l", 0.0)))
    if new_signals and sig_graph:
        n = len(sig_graph)
        signal_rows.append((
            label,
            sum(sig_bm25) / n,
            sum(sig_graph) / n,
            sum(sig_sem) / n,
            sum(sig_learned) / n,
            n,
        ))

    hits = 0
    read_tok_ctx = 0
    read_ranges_done = set()
    missed = []
    for gsym, gfile in gt.items():
        if gsym in returned_syms:
            hits += 1
            f, sline, eline = returned_syms[gsym]
            key = (f, sline // 15)
            if key not in read_ranges_done:
                read_ranges_done.add(key)
                read_tok_ctx += snippet_tokens(f, sline, eline, pad=6)
        else:
            missed.append(gsym)
            # Honest recall penalty: agent must read the full file for missed symbols.
            key = (gfile, "full")
            if key not in read_ranges_done:
                read_ranges_done.add(key)
                read_tok_ctx += full_file_tokens(gfile)

    agt_ctx_tok = ctx_req_tok + ctx_mcp_tok + read_tok_ctx

    # 2. Without get_task_context (individual discovery tools + full file Reads)
    ind_calls = [
        ("find_symbol", {"query": sym}),
        ("find_callers", {"symbol": sym}),
        ("find_callees", {"symbol": sym}),
        ("find_importers", {"target": tfile}),
        ("find_impact", {"target": sym, "depth": 3}),
        ("get_symbol_outline", {"path": tfile}),
    ]
    ind_res = run_mcp(ind_calls)
    ind_mcp_tok = sum(est_tokens(json.dumps(v)) for v in ind_res.values())
    ind_req_tok = sum(est_tokens(json.dumps(a)) for _, a in ind_calls)

    read_files_ind = set(gt.values())
    read_tok_ind = sum(full_file_tokens(f) for f in read_files_ind)
    agt_ind_tok = ind_req_tok + ind_mcp_tok + read_tok_ind

    tot_hits += hits
    tot_gt += len(gt)
    tot_mcp_ctx += ctx_mcp_tok
    tot_mcp_ind += ind_mcp_tok
    tot_agt_ctx += agt_ctx_tok
    tot_agt_ind += agt_ind_tok
    if missed:
        missed_details.append((label, missed))

    recall_str = f"{hits}/{len(gt)}"
    print(f"{label:<28} {recall_str:>6} {ctx_mcp_tok:>9} {ind_mcp_tok:>9} {agt_ctx_tok:>9} {agt_ind_tok:>9}")

print("-" * 77)
def fmt_delta(before: int, after: int) -> str:
    if before == 0:
        return "n/a"
    pct = ((after - before) / before) * 100.0
    if pct <= 0:
        return f"{abs(pct):.1f}% smaller"
    return f"{pct:.1f}% larger"

recall_pct = (tot_hits / tot_gt) * 100.0 if tot_gt else 0.0
print(f"{'TOTAL':<28} {f'{tot_hits}/{tot_gt}':>6} {tot_mcp_ctx:>9} {tot_mcp_ind:>9} {tot_agt_ctx:>9} {tot_agt_ind:>9}")
print(f"\nGround-truth recall: {tot_hits}/{tot_gt} ({recall_pct:.1f}%)")
print(f"MCP payload tokens:  {tot_mcp_ind} -> {tot_mcp_ctx} ({fmt_delta(tot_mcp_ind, tot_mcp_ctx)})")
print(f"Agent total tokens:  {tot_agt_ind} -> {tot_agt_ctx} ({fmt_delta(tot_agt_ind, tot_agt_ctx)})")
print(f"MCP calls: {len(tasks)} (with get_task_context) vs {len(tasks)*6} (individual tools)")
if missed_details:
    print("\nRecall gaps (missed ground-truth symbols):")
    for label, missed in missed_details:
        print(f"  - {label}: {', '.join(missed)}")
else:
    print("\nRecall gaps: none")

if new_signals:
    print("\nRetrieval signals breakdown (mean per entry, [retrieval] hybrid = true):")
    if signal_rows:
        print(f"{'Task':<28} {'n':>3} {'bm25':>7} {'graph':>7} {'sem':>7} {'learn':>7}")
        print("-" * 64)
        for label, bm25, graph, sem, learned, n in signal_rows:
            print(f"{label:<28} {n:>3} {bm25:>7.3f} {graph:>7.3f} {sem:>7.3f} {learned:>7.3f}")
    else:
        print("  (no retrieval_signals returned; confirm [retrieval] hybrid = true)")

if run_semantic_after:
    sem_tasks = [
        ("signin credential workflow", "Fix signin credential workflow", ["verify_token"]),
        ("access control rbac", "Review access control rbac", ["has_permission", "lookup_role"]),
        ("payment reversal handling", "Investigate payment reversal handling", ["refund_charge"]),
        ("customer alert delivery", "Debug customer alert delivery", ["enqueue_email", "send_order_confirmation"]),
        ("response paging cap", "Adjust response paging cap", ["normalize_limit"]),
        ("failure exception backoff", "Tune failure exception backoff", ["is_retryable"]),
    ]
    print(f"\nCombined wording-mismatch fixture (hybrid=true, embeddings=true): {len(sem_tasks)} tasks")
    print(f"{'Task':<28} {'Recall':>6} {'MCP(ctx)':>9} {'Top sem':>8}")
    print("-" * 55)
    s_hits = s_gt = s_tok = s_max = 0
    for label, desc, expected in sem_tasks:
        res = run_mcp([("get_task_context", {"task_description": desc, "max_tokens": 2000})])[2]
        tok = est_tokens(json.dumps(res))
        entries = res.get("entries", [])
        syms = [e["symbol"].split("::")[-1].split(".")[-1] for e in entries]
        hits = sum(1 for x in expected if x in syms)
        top_sem = max((float(e.get("retrieval_signals", {}).get("s", 0.0)) for e in entries), default=0.0)
        s_hits += hits
        s_gt += len(expected)
        s_tok += tok
        s_max = max(s_max, tok)
        print(f"{label:<28} {f'{hits}/{len(expected)}':>6} {tok:>9} {top_sem:>8.2f}")
    print("-" * 55)
    print(f"{'TOTAL':<28} {f'{s_hits}/{s_gt}':>6} {s_tok:>9} {'max=' + str(s_max):>8}")
PY
