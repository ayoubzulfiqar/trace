# Zod Benchmark Reproduction (Tree-sitter + SCIP)

## Install `scip-typescript`

```bash
npm install -g @sourcegraph/scip-typescript
# Or into a local temp prefix:
npm install --prefix /tmp/scip-ts-tool @sourcegraph/scip-typescript
```

## Generate & ingest SCIP index

```bash
cd benchmarks/repos/zod
scip-typescript index --no-progress-bar packages/zod
mkdir -p .trace
printf '[scip]\nenabled = true\n' > .trace/config.toml
trace scip ingest index.scip --lang typescript --root .
trace scip status --root .
```

## Run the benchmark

```bash
trace bench --fixture benchmarks/repos/zod --tasks benchmarks/zod/tasks.json --json
```

## Audit history (denominator change: 35 → 33 symbols)

- **Total symbols before audit:** `35`
- **Total symbols after audit:** `33`
- **"All 20 tasks"** refers to the **task count** (20 tasks unchanged), **not** the ground-truth symbol count.
- **Two symbols dropped (why `25/33` and `24/35` are not directly comparable):**
  1. `deepPartialify` (from task `fix mergeShapes keys`): all 3 grep hits in `packages/zod/src/v3/types.ts` (`lines 2739, 2759, 2767`) were **commented-out code**; `packages/zod/src/` contains `0` uncommented call sites of `mergeShapes(...)`.
  2. `mergeValues` (from task `refactor addIssueToContext`): the old entry listed **two** sibling top-level functions (`handleResults`, `mergeValues`) via line-proximity grep, which were replaced with the **single** verified enclosing class (`ZodString` at `v3/types.ts:740`), reducing that task's expected count from 3 to 2.

## Corrections (Ground-Truth Audit at `43ef188`)

During the initial Phase 1.1 task authoring, a line-proximity grep script missed TypeScript `class` methods and `core.$constructor(...)` arrow callbacks, attributing several call sites to sibling top-level `function` declarations (and matching commented-out `mergeShapes` calls). Every task in `tasks.json` was re-audited directly against `benchmarks/repos/zod` at commit `43ef188`:

### Worked example: `rename cleanRegex`

- **Old (wrong):** `["cleanRegex", "handleUnionResults", "handleOptionalResult"]`
- **New (correct):** `["cleanRegex", "$ZodUnion", "$ZodOptional"]`
- **Verified call sites:**
  - `packages/zod/src/v4/core/schemas.ts:2516` inside `export const $ZodUnion = core.$constructor(...)` (`util.defineLazyInternal(inst, "pattern", ...)`)
  - `packages/zod/src/v4/core/schemas.ts:3987` inside `export const $ZodOptional = core.$constructor(...)` (`util.defineLazyInternal(inst, "pattern", ...)`)
  - (`handleUnionResults` at line `2462` and `handleOptionalResult` at line `3965` are sibling functions that do **not** call `cleanRegex`.)

### All audited corrections

| Task | Old (wrong) | New (correct) | Source call site |
| --- | --- | --- | --- |
| `rename cleanRegex` | `handleUnionResults`, `handleOptionalResult` | `$ZodUnion`, `$ZodOptional` | `v4/core/schemas.ts:2516`, `3987` |
| `rename escapeRegex` | `handleSetResult` | `$ZodEnum` | `v4/core/schemas.ts:3709` |
| `fix isAborted check` | `mergeValues` | `ZodIntersection` | `v3/types.ts:3310` |
| `fix isAsync check` | `processCreateParams` | `ZodCatch` | `v3/types.ts:4650` |
| `fix mergeShapes keys` | `deepPartialify` | *(removed — 0 uncommented call sites)* | `v3/types.ts:2739,2759,2767` (commented out) |
| `fix getParsedType null` | `mergeValues` | `_getType` | `v3/types.ts:173` |
| `refactor addIssueToContext` | `handleResults`, `mergeValues` | `ZodString` | `v3/types.ts:740` |
| `add safeParseAsync option` | `validateFallback` | `_safeEncodeAsync` | `v4/core/parse.ts:313` |
| `add encode validator hook` | `encodeValue` | `_encode` | `v4/classic/schemas.ts:324` |
