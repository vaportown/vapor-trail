<p align="center"><a href="https://vapor.town/studio#trail"><img src="https://vapor.town/studio-icons/trail.svg" width="80" height="80" alt="Vapor Trail"></a></p>

# Vapor Trail

A local account of agent work. Trail reads native Codex, Claude Code and Antigravity transcripts, reduces each exchange to its request, outcome, model usage and tool timings, and prices the measured work in **fuel**. It runs independently and as the accounting tool for [Vapor](https://github.com/vaportown/vapor) and the [Buildlog](https://vapor.town/buildlog).

## Install and inspect

Use Python 3.9 or newer on macOS or Linux. The executable zipapp needs only the standard library. Download the immutable GitHub release, verify the asset, and run it locally.

```sh
gh release download v0.1.1 --repo vaportown/vapor-trail --pattern vapor-trail.pyz
gh release verify-asset v0.1.1 vapor-trail.pyz --repo vaportown/vapor-trail
python3 -I vapor-trail.pyz --version
python3 -I vapor-trail.pyz sync
python3 -I vapor-trail.pyz status
```

From the matching source checkout, `python3 tools/install.py vapor-trail.pyz --sha256 DIGEST --background` installs `~/.local/bin/trail` and schedules metadata-only indexing every 15 minutes with launchd or a systemd user timer. Obtain DIGEST from the verified release. Omit `--background` for a command-line installation. Developers can run `python3 -m trail` from the checkout or install the Python package into a virtual environment with `pip install .`.

```sh
trail sync
trail status --json
trail list --since 2026-12-01 --limit 10
trail show EXCHANGE_ID --include-text
trail fuel --exchange EXCHANGE_ID
trail export --format exchanges --output receipts.jsonl
```

The ledger lives at `$XDG_DATA_HOME/vapor-trail/trail.sqlite3`, defaulting to `~/.local/share/vapor-trail/trail.sqlite3`. Use `TRAIL_DB` or `trail --db PATH …` for an isolated ledger. Initial sync reads local histories. Subsequent imports use per-source offsets, file identity and content anchors. Replays and source changes update the database transactionally. Use `sync --codex DIR`, `--claude DIR`, or `--agy DIR` to scope discovery. `sync --project example --codex DIR` explicitly binds an eligible source to a project.

### The private record

`show` and the versioned JSONL exchange export carry the model, disjoint token counts, timestamps, parent/worker relationship, completion state, tool names and timing evidence. Interrupted work can have no final answer. Parallel tools have both summed duration and union duration. By default Trail retains metadata. `show ID --include-text` can read the original matching source on demand. `sync --include-text` opts the selected sources into local storage of prompts and final answers. Arguments, diffs, tool result bodies and intermediate reasoning stay out of the exchange projection. Known inbound-mail activity is excluded. Keep private ledgers and exchange exports outside shared worktrees.

Python callers can use `trail.index.open_db(path)` and query the public views `trail_exchanges`, `trail_usage` and `trail_tools`. `trail.pricing.price_call(row)` returns integer microfuel or `None`. Use the actual model and token counters. A provider's cumulative history, repeated streaming records, and aggregate parent/worker totals can describe the same call.

### Fuel, task budgets and routing

**One fuel is one US cent of reference model usage.** One million microfuel make one fuel. Trail prices disjoint fresh input, cache hits, writes, and output at standard service rates. Reported long cache lifetimes replace the short write price. The reference assumes the standard short write lifetime when a client omits it. A long-context price applies to a qualifying individual request. Where a cumulative delta crosses a price boundary and the request size is ambiguous, its cost stays unknown. Pricing coverage accompanies every total.

```sh
trail fuel
trail task docs-fix --kind docs --budget 100 --exchange EXCHANGE_ID
trail task docs-fix --outcome accepted --evidence https://github.com/ORG/REPO/pull/123
trail fuel --task docs-fix
trail estimate --kind docs --budget 100
trail fuel --account PAYER_ALIAS --month 2026-12 --fee 200
```

Assign all contributing exchanges, including attributable worker exchanges and retries, to a task by repeating `--exchange`. Record failed or abandoned attempts as well as verified deliveries. Estimates report the sample size, observed fuel, token-class and elapsed-time percentiles, priced fuel per accepted result, and incomplete tasks. The monthly comparison divides observed API-equivalent value by the actual fee supplied. Coverage describes the available records.

### Account forecasts

```sh
trail accounts
trail baseline
trail meter --account sample --provider openai --bucket weekly --used 35 --at 1800000000 --reset 1800200000 --plan pro
trail plan --account sample --provider openai --sku 'ChatGPT Pro 200' --at 1800000000
trail forecast --account sample --model gpt-6.2-sol --fuel 100 --as-of 1800000030
```

Codex imports also preserve changes in native quota readings and the latest confirmation. Unbound historical observations appear under an unknown payer in `accounts`. Only account-verified readings train an account forecast.

A meter is a dated observation from one payer, provider and named bucket. The built-in Vapor integration supplies eligible observations from the signed-in clients. For standalone collection, send meter observations as they arrive with `meter` or an atomic JSON array to `meter-batch`. Rows contain `account, provider, bucket, used, reset, at` and optional `plan`. Timestamps are UTC Unix seconds. Preserve provider-reported plan names and unknown variants. Bind payer identities only from a verified source or lease. A resumed session can switch payer.

Trail learns from changes within a quota window. It reports measured intervals, unattributed movement, held-out prediction error, a fuel range, active-time and clock-time runway where measurable, and whether a reset is likely to arrive first. A model-specific token-weight fit needs independently varying usage and a held-out comparison against the simpler fuel rate. Use `forecast --model MODEL --mix FRESH READ WRITE OUTPUT` for that projection. Stale, expired, conflicting or insufficient evidence leaves applicable forecasts unknown. A published ceiling is displayed as a dated workload benchmark. The forecast never purchases credits or changes accounts.

When a provider supplies only a broad plan name, confirm the exact SKU from your subscription with `trail plan`. Trail dates this confirmation, preserves the reported name, and retires it when a changed provider plan appears. A fresh weekly meter and a matching published benchmark produce an illustrative fuel balance at the study’s model and workload mix. The conversion uses a 365.25-day year and linear weekly consumption. Model-specific caps are shown in the source rows. Account fit and empirical runway continue to use measured drawdown.

### Buildlog

`trail export --format buildlog --scope manifest.json --output trail.cache.json` produces a bounded projection for already approved public events. Public event identifiers, numeric counts, observed fuel and timing coverage cross this boundary. The site verifies the exact scope before using the data. Unscoped daily aggregates and private JSONL exchange exports are separate outputs. The public contract and publication process live with the [Buildlog](https://github.com/vaportown/vaportown/blob/main/buildlog/EDITORIAL.md).

### Reference data and verification

The reference basis is `models.dev/2026-12-06/standard-text-v1`. Its source snapshot and MIT notice are in `reference/`. The scoped rates are bundled with the executable. The reference guide for Antigravity's model/effort identifiers is [Google's model guide](https://antigravity.google/docs/models/). The December 3 subscription examples are attributed workload ceilings from [SemiAnalysis](https://x.com/SemiAnalysis_/status/2128294227326926985), with its [measurement method](https://newsletter.semianalysis.com/p/anthropic-subscriptions-offer-5x). The original snapshot and raw per-call counters permit reproducible comparisons independently of later price changes.

```sh
python3 tools/refresh_prices.py reference/models.dev-2026-12-06.json.gz --date 2026-12-06 --out trail/rates.json
python3 -m unittest discover -s tests
python3 tools/package.py dist/vapor-trail.pyz
```
