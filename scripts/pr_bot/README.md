# `trace` PR Bot

Lightweight Python script that runs `trace`'s offline `compare_branches` tool between two git refs and formats a Markdown symbol diff (added/modified/removed with risk levels and an optional reviewer checklist).

Requires `[risk] enabled = true` in `.trace/config.toml`.

```bash
# Print Markdown comment locally
python3 scripts/pr_bot/pr_bot.py --repo . --base origin/main --head HEAD --checklist

# Post directly to a GitHub PR
GITHUB_TOKEN=... GITHUB_REPOSITORY=org/repo PR_NUMBER=42 \
  python3 scripts/pr_bot/pr_bot.py --repo . --base origin/main --head HEAD --checklist --post-github
```
