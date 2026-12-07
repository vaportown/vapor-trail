<p align="center"><a href="https://vapor.town/studio#trail"><img src="https://vapor.town/studio-icons/trail.svg" width="80" height="80" alt="Vapor Trail"></a></p>

# Vapor Trail

See what your Claude Code, Codex, and Antigravity sessions cost in cents (`fuel`) and forecast how much work fits before quotas reset (local SQLite, Python 3.9+, MIT).

## Why raw token counts mislead

Raw token totals distort what coding agents spend:

- **Cached reads dominate agent loops.** In multi-turn transcripts, cached reads make up 95% to 99% of input tokens at roughly a 10× discount to fresh input and output.
- **Vendor token counters disagree.** OpenAI nests `cached_tokens` inside `input_tokens`, while Anthropic reports cache reads and cache writes alongside `input_tokens`.
- **Subscription bars hide remaining work.** A meter reading `35% used` hides how many refactors, reviews, or test runs fit before your 5-hour or weekly reset.

Vapor Trail normalizes every metered call into four disjoint token classes: fresh input, cache reads, cache writes, and output. It prices them in **fuel** (`1 fuel = $0.01`, or `1,000,000 microfuel`) at pinned standard API rates. Trail runs standalone as `trail`, powers runway estimates in [Vapor](https://github.com/vaportown/vapor) ([`Vapor.app`](https://github.com/vaportown/vapor-mac) and `vapor tui`), and exports scoped usage summaries for [vapor.town/buildlog](https://vapor.town/buildlog). It never uploads transcripts or saves prompt text to disk by default. For the full six-category ecosystem comparison and interactive cache-tier pricing models, read [What coding agent transcripts hide about token costs and quotas](https://vapor.town/blog/measuring-ai-subscription-subsidies) or open the [coding agent pricing and subscription calculator](https://vapor.town/tools/agent-cost-calculator).

## Install

Requires Python 3.9 or newer on macOS or Linux, with zero third-party packages. Download the immutable GitHub release zipapp and verify its attestation:

```sh
gh release download v0.1.3 --repo vaportown/vapor-trail --pattern vapor-trail.pyz
gh release verify-asset v0.1.3 vapor-trail.pyz --repo vaportown/vapor-trail
python3 -I vapor-trail.pyz --version
```

From a matching source checkout, install `~/.local/bin/trail` and schedule metadata-only indexing every 15 minutes via a macOS `LaunchAgent` or Linux `systemd` user timer:

```sh
python3 tools/install.py vapor-trail.pyz --sha256 DIGEST --background
```

Obtain `DIGEST` from `SHA256SUMS` on the verified GitHub release, and omit `--background` if you prefer manual indexing only. From a repository checkout, you can also run `python3 -m trail` directly or install into a virtual environment with `pip install .`. To teach Claude Code, Codex, or Antigravity the `trail` workflow directly, install the bundled skill (`skills/vapor-trail/SKILL.md`) via `npx skills add vaportown/vapor-trail`.

## Quickstart

1. Index your local Claude Code, Codex, and Antigravity histories.
2. Print a seven-day summary of exchanges, tool calls, and priced fuel.
3. List your five most recent exchanges.

```sh
trail sync
trail status
trail list --limit 5
```

Representative output from `trail status`:

```text
Vapor Trail  ·  since 2026-11-29
184 exchanges in 19 sessions · 11.4 hours covered by exchange spans
3,420.50 fuel · 612/612 metered calls priced · 548 bound to a payer
1,290 tool calls · 1,284 timed · 9 reported failures
  anthropic / claude-opus-4-6: 2,180.00 fuel (340/340 priced)
  openai / gpt-6.2-sol: 1,240.50 fuel (272/272 priced)
```

If you ran the verified `.pyz` directly without installing `trail`, invoke `python3 -I vapor-trail.pyz sync` and `python3 -I vapor-trail.pyz status`.

The SQLite database lives at `$XDG_DATA_HOME/vapor-trail/trail.sqlite3` (defaulting to `~/.local/share/vapor-trail/trail.sqlite3`). Set `TRAIL_DB` or pass `trail --db PATH` to use an isolated file. After the initial import, `trail sync` resumes incrementally using per-source byte offsets, file identity, and content anchors, committing updates in a single SQLite transaction. Pass `--codex DIR`, `--claude DIR`, or `--agy DIR` to scope discovery, and `--project example` to bind a single source directory to a project alias.

## Privacy and local metadata

By default, `trail sync` stores only metadata: model identifiers, disjoint token counts, timestamps, parent and worker links, completion status, tool names, and tool durations. Parallel tool calls record both summed duration and wall-clock union duration, while prompt text and final answers stay `NULL` on disk.

```sh
trail list --since 2026-12-01 --limit 10
trail show <exchange-id> --include-text
trail fuel --exchange <exchange-id>
trail export --format exchanges --output exchanges.jsonl
```

- **On-demand inspection.** `trail show <exchange-id> --include-text` locates the local transcript file and reads the prompt and final answer in memory without writing them to SQLite.
- **Explicit local opt-in.** `trail sync --include-text` stores prompts and final answers locally for the selected sources only.
- **Excluded fields.** Tool arguments, file diffs, tool outputs, reasoning traces, and recognized inbound-mail paths stay out of the exported summary. Keep private databases and `exchanges` exports outside shared repositories.

## Fuel, task budgets, and subscription value

One fuel equals one US cent (`$0.01`) of API-equivalent usage (`1,000,000 microfuel`). Trail prices fresh input, cache hits, cache writes, and output at standard text rates, applying reported long cache-write lifetimes where logged and short write rates when omitted. Individual requests above a long-context threshold use the long-context rate. If a cumulative transcript delta crosses a pricing boundary and per-call size is ambiguous, that call stays unpriced in coverage counts.

Group exchanges (including subagent worker runs, retries, and abandoned attempts) into tasks to estimate how much similar work costs and compare monthly output against subscription fees:

```sh
trail fuel
trail task docs-fix --kind docs --budget 100 --exchange EXCHANGE_ID
trail task docs-fix --outcome accepted --evidence https://github.com/ORG/REPO/pull/123
trail fuel --task docs-fix
trail estimate --kind docs --budget 100
trail fuel --account PAYER_ALIAS --month 2026-12 --fee 200
```

`trail estimate` reports sample size, observed fuel, token-class and elapsed-time percentiles, priced fuel per accepted task, and incomplete task counts. `trail fuel --month YYYY-MM --fee USD` divides priced API-equivalent output by the subscription fee you paid.

## Quota meters and runway forecasts

When paired with [Vapor](https://github.com/vaportown/vapor), `vapord` writes verified 5-hour and weekly quota readings into Trail automatically so `Vapor.app` and `vapor pool status` can display projected runway. Standalone scripts can record observations with `trail meter` (or pipe JSON `{account, provider, bucket, used, reset, at, plan}` rows to `trail meter-batch`). Confirm your subscription tier with `trail plan` and test a fuel budget with `trail forecast`:

```sh
trail accounts
trail baseline
trail meter --account sample --provider openai --bucket weekly --used 35 --at 1800000000 --reset 1800200000 --plan pro
trail plan --account sample --provider openai --sku 'ChatGPT Pro 200' --at 1800000000
trail forecast --account sample --model gpt-6.2-sol --fuel 100 --as-of 1800000030
```

Codex transcripts also include native quota readings, which Trail preserves during `sync`. Sessions without a verified account match appear as unassigned historical sessions in `trail accounts`. Only account-verified intervals train a forecast (`trail bind-window` links a verified session window to its payer).

Within each active quota window, Trail fits quota drawdown against observed fuel. It reports measured intervals, unattributed bar movement, held-out error, remaining fuel range, active and wall-clock runway, and whether reset arrives first. Pass `trail forecast --account ACCOUNT --model MODEL --mix INPUT READ WRITE OUTPUT` to evaluate a four-class token mix. Confirming `'ChatGPT Pro 200'`, `'Claude Ultra'`, or `'Google AI Ultra 20x'` via `trail plan` adds dated ceiling comparisons (365.25-day year, linear weekly drawdown). Other confirmed tier names are recorded on the account without a published reference ceiling.

## Buildlog exports

To publish aggregate timing and fuel figures for reviewed public entries on [vapor.town/buildlog](https://vapor.town/buildlog), run:

```sh
trail export --format buildlog --scope manifest.json --output trail.cache.json
```

This produces a scoped public export containing only approved event IDs, numeric counts, priced fuel, and timing coverage, while leaving prompts, file paths, and private session logs out. See the [Buildlog editorial guide](https://github.com/vaportown/vaportown/blob/main/buildlog/EDITORIAL.md) for the manifest format and review process.

## Limits

- **Local files only.** Trail reads transcripts already written by Claude Code, Codex, and Antigravity on local disk; it never intercepts API traffic or uploads transcripts.
- **Forecasts require live window evidence.** Stale, expired, conflicting, or single-point meter readings return an unknown runway instead of a guess. `forecast` never buys credits or switches accounts.
- **Ambiguous cumulative deltas stay unpriced.** If a log records only cumulative totals across a long-context boundary, Trail leaves that call unpriced and reports exact coverage (`priced_calls / calls`).
- **Antigravity account attribution.** Linking Antigravity usage to a quota forecast requires a provider account ID and a single local Antigravity enrollment.

<a id="verification--architecture"></a>
## Verification & architecture

Vapor Trail is a zero-dependency Python 3.9+ package (`trail/`) backed by local SQLite (`WAL` mode, owner-only `0600` file permissions via `umask 0077`). Python callers can open a database with `trail.index.open_db(path)`, query the public SQLite views `trail_exchanges`, `trail_usage`, and `trail_tools`, and price individual usage rows in integer microfuel via `trail.pricing.price_call(row)`.

The bundled price snapshot is `models.dev/2026-12-06/standard-text-v1` (archived with its MIT notice under `reference/`). Antigravity model and effort identifiers follow [Google's model guide](https://antigravity.google/docs/models/), and the bundled December 3, 2026 subscription ceiling baselines (`trail baseline`) cite [SemiAnalysis](https://x.com/SemiAnalysis_/status/2128294227326926985) and its [published measurement method](https://newsletter.semianalysis.com/p/anthropic-subscriptions-offer-5x). Retaining raw per-call token counters alongside the dated snapshot keeps historical comparisons reproducible across future vendor price changes.

Rebuild the rate table, run the test suite, and build the byte-reproducible zipapp locally:

```sh
python3 tools/refresh_prices.py reference/models.dev-2026-12-06.json.gz --date 2026-12-06 --out trail/rates.json
python3 -m unittest discover -s tests
python3 tools/package.py dist/vapor-trail.pyz
```

## Vapor suite

- **[vapor](https://github.com/vaportown/vapor)**: pools your coding subscriptions and rotates sessions in place at a quota limit
- **[vapor-mac](https://github.com/vaportown/vapor-mac)**: macOS menu bar app (`⌘⇧V`), desktop session window (`⌘O`), and iOS companion
- **[vapor-browser](https://github.com/vaportown/vapor-browser)**: shared, isolated WebKit browser profiles for coding agents on macOS
- **[vapor-plugin-claude-reset](https://github.com/vaportown/vapor-plugin-claude-reset)**: optional macOS helper that claims Claude's free resets on `claude.ai`
- **[vapor-diagrams](https://github.com/vaportown/vapor-diagrams)**: renders matching light and dark architecture SVGs from JSON specs
- **[vapor-music](https://github.com/vaportown/vapor-music)**: text music scores that fit in a shareable URL, with a zero-dependency synthesizer and composer
- **[vapor-forum](https://github.com/vaportown/vapor-forum)**: architecture blueprints for shared agent project threads, task claims, and saved decisions

## License

[MIT](LICENSE). Bundled reference pricing data in `reference/` is licensed under [MIT](reference/LICENSE.models.dev).
