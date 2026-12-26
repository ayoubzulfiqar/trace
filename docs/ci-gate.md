# CI/CD Architectural Gate

Enforce architectural rules, dependency cycles, frozen paths, and optional blast-radius ceilings on every pull request or merge request.

## GitHub Actions (reusable workflow)

Reference [`.github/workflows/trace-check-reusable.yml`](../.github/workflows/trace-check-reusable.yml):

```yaml
name: Architecture Gate
on:
  pull_request:

jobs:
  trace:
    uses: ayoubzulfiqar/trace/.github/workflows/trace-check-reusable.yml@main
    with:
      strict: true
      cycles: true
      max_blast_radius: 10
      comment_pr: true
```

## Inline annotations (`--format github-actions`)

```bash
trace check --strict --cycles --max-blast-radius 10 --format github-actions
```

Violations emit GitHub Actions workflow commands:

```text
::error file=src/api.rs,line=2,title=trace[no-db-in-api]::forbidden import 'crate::db'
```

## GitLab CI

Copy [`docs/examples/gitlab-ci.yml`](examples/gitlab-ci.yml) into `.gitlab-ci.yml`.
