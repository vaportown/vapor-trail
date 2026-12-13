<p align="center"><a href="https://vapor.town/studio#trail"><img src="https://vapor.town/studio-icons/trail.svg" width="80" height="80" alt="Vapor Trail"></a></p>

# Vapor Trail

Keep a priced record of your Claude Code, Codex, and Antigravity sessions in cents (`fuel`), and forecast how much work fits before quotas reset (one local binary, SQLite, MIT).

## Why raw token counts mislead

Raw token totals distort what coding agents spend:

- **Cached reads dominate agent loops.** In multi-turn transcripts, cached reads make up 95% to 99% of input tokens at roughly a 10× discount to fresh input and output.
- **Vendor token counters disagree.** OpenAI nests `cached_tokens` inside `input_tokens`, while Anthropic reports cache reads and cache writes alongside `input_tokens`.
- **Subscription bars hide remaining work.** A meter reading `35% used` hides how many refactors, reviews, or test runs fit before your 5-hour or weekly reset.

Vapor Trail normalizes every metered call into four disjoint token classes: fresh input, cache reads, cache writes, and output. It prices them in **fuel** (`1 fuel = $0.01`, or `1,000,000 microfuel`) at pinned standard API rates. Trail runs standalone as `trail`, powers runway estimates in [Vapor](https://github.com/vaportown/vapor) ([`Vapor.app`](https://github.com/vaportown/vapor-mac) and `vapor tui`), and exports scoped usage summaries for [vapor.town/buildlog](https://vapor.town/buildlog). It never uploads transcripts or saves prompt text to disk by default. For the full six-category ecosystem comparison and interactive cache-tier pricing models, read [What coding agent transcripts hide about token costs and quotas](https://vapor.town/blog/measuring-ai-subscription-subsidies) or open the [coding agent pricing and subscription calculator](https://vapor.town/tools/agent-cost-calculator).

## Install

<!-- claim[install.targets] -->
Download one `trail` binary for your system. Pick the target below and run the commands in an empty directory.

| System | Target |
| --- | --- |
| Apple silicon Mac | `aarch64-apple-darwin` |
| Linux on ARM64 | `aarch64-unknown-linux-musl` |
| Linux on x86-64, including Alpine, Debian 12, and Ubuntu 22.04 | `x86_64-unknown-linux-musl` |
| Linux on x86-64 with glibc 2.39 or later | `x86_64-unknown-linux-gnu` |

The two musl builds are static. Trail 0.3.1 introduced the x86-64 musl release. The [GitHub CLI](https://cli.github.com/) can verify the release binary and its checksum list. The example selects Apple silicon.

```sh
target=aarch64-apple-darwin
tag=$(gh release view --repo vaportown/vapor-trail --json tagName --jq .tagName) &&
  gh release download "$tag" --repo vaportown/vapor-trail --pattern "trail-$target" --pattern SHA256SUMS &&
  gh release verify-asset "$tag" "trail-$target" --repo vaportown/vapor-trail &&
  gh release verify-asset "$tag" SHA256SUMS --repo vaportown/vapor-trail &&
  chmod 755 "trail-$target" &&
  "./trail-$target" --version
```

<!-- claim[index.revision] -->
**Before sharing an index with Vapor**, use the Trail binary bundled with your host. Run `vapor trail --version` to identify it. Test a standalone release against a separate database with `trail --db PATH`.

Vapor 0.7.8 bundled Trail 0.3.0, which reads parser revision 5. Vapor 0.7.7 and earlier stop syncing sources indexed at revision 5. A later cursor format can also require a newer reader.

The [Homebrew formula](https://github.com/vaportown/homebrew-tap/blob/main/Formula/vapor-trail.rb) can lag behind the GitHub release. Check the version before choosing this installation path.

```sh
brew info vaportown/tap/vapor-trail
brew install vaportown/tap/vapor-trail
```

<!-- claim[install.schedule] -->
For the GitHub download, install to `~/.local/bin/trail` after both verification commands succeed. The installer checks the executable against the supplied digest. Pass `--prefix DIR` to choose another directory.

```sh
"./trail-$target" install --sha256 "$(awk -v f="trail-$target" '$2 == f {print $1}' SHA256SUMS)"
```

Add `--background` to request metadata indexing every 15 minutes through a macOS LaunchAgent or a Linux systemd user timer. Leave it out for manual indexing.

Upgrading from Trail 0.1 replaces the `vapor-trail.pyz` launcher and keeps the database. A parser revision change can make `sync` read a source again. On macOS, let the 0.1 indexing job finish, then run `launchctl bootout gui/$(id -u)/town.vapor.trail.index` before installing with `--background`.

To give Claude Code, Codex, or Antigravity the [Trail skill](skills/vapor-trail/SKILL.md), run `npx skills add vaportown/vapor-trail`.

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

If you skipped `trail install`, run the downloaded binary directly, for example `./trail-aarch64-apple-darwin sync`.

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

One fuel equals one US cent (`$0.01`) of API-equivalent usage (`1,000,000 microfuel`). Trail prices fresh input, cache hits, cache writes, and output at standard text rates, applying reported long cache-write lifetimes where logged and short write rates when omitted. Individual requests above a long-context threshold use the long-context rate. A Codex usage record without a model takes the model its turn context named when the record carries that turn's ID. Otherwise the call is unpriced. If a cumulative transcript delta crosses a pricing boundary and per-call size is ambiguous, that call stays unpriced in coverage counts.

Run `trail turn-fuel EXCHANGE_ID` to compare a finished turn with earlier turns in your local index.
Use an exchange ID from `trail list`. The JSON includes the price basis, measured microfuel, comparison count, and percentile.
A percentile of 80 means the turn cost more than roughly four fifths of the comparison group.
Equal costs share the middle rank.

Trail considers the preceding 256 visible parent exchanges and joins segments of the same native Codex turn.
Only fully priced, finished turns ending before the selected turn began enter the comparison.
Trail withholds the percentile below five examples and explains missing measurements, including worker usage it cannot attribute.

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

Run `trail estimate --kind docs --validate-fuel` to see how earlier costs predicted later work of the same kind.
Trail pools model choices and includes failed and abandoned attempts.
Each example needs priced usage and terminal times for every linked exchange.

Trail reserves the latest third of examples by start time and learns two budgets from earlier work.
Examples still running at the cutoff stay out of training. Examples starting together stay together.
With five training examples and three later examples, the report shows the median budget’s mean absolute error in fuel.
It also counts how often the earlier 90th-percentile budget covered later work.
Smaller samples return counts and null metrics. The comparison uses the kinds and receipts currently in your index.

To generate a ready-to-paste GitHub profile `README.md` SVG scorecard showing your 30-day API-equivalent spend, subscription subsidy multiple, and prompt-cache hit rate (with zero prompt bytes uploaded):

```sh
trail badge --markdown --days 30 --fee 200
```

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

## Read human prompts for local search

A local search host can request selected human prompts from a session you authorized for indexing. Use `session_id` and the exchange IDs from `trail list` to build a request.

```json
{"session_id":"codex:0123456789abcdef01234567","exchange_ids":["e_0123456789abcdef01234567"]}
```

```sh
trail history-documents < request.json
```

Trail locates the registered source in the standard roots. You can supply its path in the optional `source` field for custom locations. The command replays one source in memory and returns the requested human prompts on standard output. The search host must scrub text and apply its retention choices before writing search documents. Read the response locally through a pipe when prompts contain personal information.

The reply identifies the session, harness, source kind, and project alias when available. Each document includes a stable exchange ID. `upsert` includes its UTC Unix start time and current human prompt. `suppress` removes this session's corresponding document when the prompt is excluded or its verified source confirms its absence. `unavailable` preserves the previous document when the source is missing, inaccessible, changed since indexing, or ambiguous.

Recheck both previously indexed IDs and current ones to reconcile removals. Revoking a session's search access removes all its search documents at the host. Counts in every response report how many requested documents to update, suppress, or preserve. Each request accepts up to 64 exchange IDs, 128 MiB per source, and 64 KiB per returned prompt. Trail stores no turn or chapter summaries. Supply scrubbed derived summaries separately when available.

## Supply one finished turn to a summary worker

An authorized local worker can request one canonical finished parent turn. Give it the session and the first exchange ID from the expanded indexed chapter. Use the optional `source` field for a transcript outside the standard roots.

```sh
trail summary-input < turn-selection.json
```

```json
{"session_id":"codex:0123456789abcdef01234567","exchange_id":"e_0123456789abcdef01234567"}
```

A `ready` result identifies the ordinal, previous canonical exchange, member exchange IDs, start time, source revision, and completed outcome. It includes human prompt and final reply segments from that turn in order. The worker must have separate permission to read these fields, scrub them before sending them to a permitted provider, and avoid logging the pipe. An import of prompts for search does not grant that permission.

Set `metadata_only` to `true` to obtain the source revision without printing either text field. A request with `expected_revision` rechecks the current source without returning its text. Publish a derived result only on `verified`. On `suppress`, withdraw derived text that used this turn. On `unavailable`, defer the job and keep the input out of the model. Trail withholds open, failed, interrupted, ambiguous, partial, or oversized turns. Indexed chapters continue to show the native failure or interruption status. Each request accepts at most 32 segments and 32 KiB of combined text from a source of at most 128 MiB.

Use `trail summary-verify` before displaying previously saved summaries. Supply a session and its ordered turn revisions on standard input. The first entry must identify the session’s first turn.

```json
{"session_id":"codex:0123456789abcdef01234567","revisions":[{"exchange_id":"e_0123456789abcdef01234567","expected_revision":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}]}
```

Trail checks the entire sequence against one reading of the original file. A successful check returns `{"action":"verified","count":1}` for this example. A changed turn, grouped member, or unavailable file prevents verification. The response contains no transcript text.


Price a worker's observed input, output, cache-read, and cache-write counts with `trail helper-receipt`. It reads one normalized JSON object from standard input. Supply the optional `cache_write_1h` count when known. The result has the same price basis as turn Fuel. A missing rate or an ambiguous long-context tier leaves the amount unknown. The command calculates a price without opening an index or charging a Mission.

```json
{"provider":"anthropic","model":"claude-sonnet-4-6","input":1000,"cache_read":0,"cache_write":0,"output":100}
```

## Read a session by chapter

`trail chapters` reads already summarized turns from standard input. Use it when your helper supplies both a short turn summary and the running chapter summary. It prints JSON and keeps the input in memory.

```sh
trail chapters < digests.json
trail chapters --expand 1 < digests.json
```

The document describes one trail lane. Number its finished turns from 1 across harness changes. For example, two finished turns can advance the same objective.

```json
{
  "finished_turns": 2,
  "digests": [
    {"turn":1,"revision":1,"previous_revision":0,"starts_chapter":true,"turn_summary":"Found the missing file.","chapter_summary":"Located the file that the release needs."},
    {"turn":2,"revision":1,"previous_revision":1,"starts_chapter":false,"turn_summary":"Restored the file.","chapter_summary":"Found and restored the file that the release needs."}
  ]
}
```

The reader shows each chapter's latest summary and inclusive turn range. The latest turn appears separately unless you expanded its chapter. `--expand` takes the chapter's opening turn number.

Increase a turn's revision whenever its result or its input changes. Each digest names the revision of the previous turn the helper used. Delivery order and repeated identical digests leave the result unchanged. `pending_from` identifies the first missing turn or stale result. Rebuild from that turn to show the rest. Each document may hold up to 4 MiB. Summary fields accept nonblank, single-line text up to 512 characters per turn and 2,048 per chapter.

For a session already in your index, take its `session_id` from `trail list` and run:

```sh
trail chapters --from-session SESSION_ID --expand 1
```

Use `trail chapters --from-session SESSION_ID --completion-only` to check whether a session's own harness recorded a successful turn.
The result contains its exchange ID and original Unix finish time in milliseconds, or `null` while there is no verified success.
Trail checks the current transcript, including appended records, and returns an error if its source is unavailable or withheld.

Use `trail chapters --from-session SESSION_ID --current-completion` to check the newest turn. The reply carries its exchange ID, native completion time and source revision. A newer open, interrupted or failed exchange yields `{"current_completed":null}`. A changed or withheld source can be unavailable. The command rereads the bounded parent transcript locally. The revision fingerprints the source identity, file metadata and cursor anchors. A caller acting later must read the current turn again. A wrapper that already has a receipt for a particular transcript can require its registered source using `--source-key KEY`, the first 24 lowercase SHA-256 hex digits of the harness name, a colon and the canonical UTF-8 path. The indexed spelling may use a directory alias. The reader checks the physical path before and after replay and also verifies the currently indexed file identity. A mismatch is unavailable.


This produces one activity chapter from the parent session's recorded outcomes, usage records, and tool counts. It reads indexed metadata without loading transcript text or calling a model. Each turn links to its first exchange, which you can pass to `trail show` or `trail turn-fuel`. The `source` field reads `indexed_activity`. The chapter stops at the first unresolved turn, identified by `pending_from`. It groups segments of the same Codex turn and covers one native session at a time.

To display topic summaries for that session, add the corresponding `exchange_id` to each digest in the earlier example. Supply only summaries you have already scrubbed for display.

```sh
trail chapters --from-session SESSION_ID --verify-digests < digests.json
```

Trail checks each digest's turn number and exchange ID together before displaying any text. The `source` field reads `supplied_digests`. A newly indexed turn can appear as pending while its summary is being prepared. Either indexed mode needs one unambiguous parent source with a complete index and up to 8,192 exchange segments. A withheld exchange makes the session unavailable.

## Approvals Vapor answered

When a client stops to ask before it runs a command or edits a file, Vapor can approve the request for you through a judge model. Vapor appends each request and its outcome to Trail, so a session's record shows what Vapor approved, which model judged it, and why. `vapor` pipes a JSON array of its `approval_updated` records to `trail record-approvals`, and each approval and state is stored once. Read them back as `vapor.approval` trail events:

```sh
trail approvals --session SESSION_ID
```

The command line, the client's reason, the working folder, and the judge's reason are stored only when Vapor passes `--include-text`. Without it, Trail keeps the action kind, the outcome, the judge's provider and model, and the times. The session shows the first recorded answer, including an answer reported after the session closed. Use `--all` to read each reported state.

### Time spent waiting for you

To measure time between a recorded escalation and its answer or withdrawal, select the wrapper session:

```sh
trail session-waits --session SESSION_ID
```

Trail opens its existing database read-only and examines up to 4,096 approval records for that session.
It uses the decision that sent the request to you as the start of the wait.
Overlapping requests count once. Missing timestamps, conflicting records, and open escalations contribute no estimated seconds.
If no interval has both endpoints, `person_wait_seconds_observed` is null.

The same report counts each observed request once under `review_decisions`.
The groups count the final confirmed approval, or a recorded escalation when no approval is confirmed.
A confirmed approval supersedes an inferred withdrawal. If an approval and a person’s answer both appear, the disposition is unclassified.
Inconsistent decision timestamps contribute no elapsed time.
Each group reports how many had usable timestamps, the nearest-rank p50 and p95, and the maximum in whole seconds.
A same-second decision measures zero. An empty timing group has null percentiles.
Requests seen only under review, withdrawn without a recorded decision, or with ambiguous disposition remain visible in the total.
The total covers the selected receipt history. Measuring uptime also requires evidence of when the session was expected to make progress.

You can also read one saved JSON page from the host's `GET /v2/events` endpoint:

```sh
trail session-waits --session SESSION_ID --events-page --host HOST --log LOG --after 0 < page.json
```

A host page can also contain launch choices for trusting a folder or copying a conversation. `launch_choices` counts each observed phase once per choice. A written key and a later advance by the client have separate counts. Only matching, ordered receipt times contribute to `input_to_advance_ms`. Its timed count shows how many choices qualify. A page can start or end between phases. Trail's local approval ledger has no launch-choice coverage and returns null for this field.


The `wrapper_lifetime` field pairs start and exit reports with matching stock reporter IDs. It shows reported elapsed whole seconds and child exit code.
The stock wrapper measures duration with a monotonic timer. The host accepts IDs from authorized reporters. Missing endpoints and conflicting reports each have their own state.
A child can run for this entire interval while waiting for a person. Measuring runnable time requires additional evidence.

Use the host, log identity, and original request cursor from the capture you trust.
Trail reads up to 500 events and 1 MiB without opening the database.
The report counts internal working, idle, and Needs You observations for that wrapper and identifies retention gaps.
Filtered pages and approval records cover only the transitions they contain. Neither source establishes how long a session was inactive.
The output contains counts, observed durations, and cursor positions. Command text, reasons, names, and session identifiers stay out of the report.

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

Vapor Trail is a Rust crate (`vapor-trail`, library `vapor_trail`) that builds the `trail` binary, with SQLite compiled in. The database runs in `WAL` mode with owner-only `0600` permissions (`umask 0077`). Other programs can query the SQLite views `trail_exchanges`, `trail_usage`, and `trail_tools` directly. Rust callers can open a database with `vapor_trail::index::open_db(path)` and price individual usage rows in integer microfuel via `vapor_trail::pricing::price_call(&row)`.

Version 0.2 replaced the Python 0.1 package with this port while keeping its command-line interface, JSON output, exit statuses, and database format. Two differential checks run on every pull request against the last Python release (commit `2975509`):

- **Reference suite replay.** `parity/harness.py` runs the Python test suite and repeats every call it makes in the Rust binary against a snapshot of the same database. It compares the JSON byte for byte, the exit status, and every table row with its SQLite storage class, and reports any change in error text.
- **Differential fuzzing.** `parity/fuzz.py` writes seeded Claude Code, Codex, and Antigravity transcripts with mutated fields, garbage lines, and partial appends. Both implementations index them step by step, then answer the same meter, forecast, task, and export commands.

The compatibility suite checks these differences against the original Python implementation. Both checks first replay a fixture for each expected difference in `parity/departures.py`.

- **Codex usage without a model.** A per-response usage record that names no model takes the model of the current turn context when it carries that turn's ID. Any other record without a model is unpriced, and so is one for a turn whose contexts named different models.
- **Worker handback.** A Claude Code worker that calls `SubagentHandback` or `StructuredOutput` completes its exchange. A later message from that worker, or an error result for that call, reopens it. A message with neither a message ID nor a request ID always counts as a later message.
- **Prompts that Vapor writes.** Vapor's continuation prompt after a rotation or a harness switch, its handoff prompt with recent screen output, the sentence it types to retry an interrupted turn, and a Mission pass prompt each open an exchange, as any prompt does. The owner's instructions in a Mission pass prompt count as your words, and the rest of these prompts counts as none. Trail recognizes a prompt only in the whole shape Vapor writes, so your own prompt that begins with the same words counts in full.
- **Price basis for settled Mission work.** A successful `trail mission-receipt` includes `basis`, the price table used to compute its `microfuel`.
- **Reasons beside a null Mission receipt.** `trail mission-receipt` prints `{"microfuel": null, "reason": NAME}` when it cannot settle. The reason is the first check that fails, in this order: each source in manifest order (its path, including a Claude Code session's `subagents` folder, before Trail reads the file), the session family, the exchanges, the workers the sessions started, and the calls.

Trail 0.2.1 and earlier have none of these departures. Trail 0.3.0 raised the parser revision from 4 to 5, so a database indexed at revision 4 re-reads its sources on the next `sync`. The schema version is 5.

Inputs that Python's JSON module accepts but Rust rejects stay errors: `NaN` and `Infinity` literals, lone UTF-16 surrogates, and nesting deeper than 128 levels. Integers beyond 64 bits are read as floating-point numbers. The argument parser also differs at the edges: option values that begin with `-` and contain a space, and numbers written with non-ASCII digits, are usage errors (exit status 2).

The bundled price snapshot is `models.dev/2026-12-06/standard-text-v1`. The archive and its MIT notice live under `reference/`. A priced `trail helper-receipt` result includes the snapshot ID in `basis`. Antigravity model and effort identifiers follow [Google's model guide](https://antigravity.google/docs/models/), and the bundled December 3, 2026 subscription ceiling baselines (`trail baseline`) cite [SemiAnalysis](https://x.com/SemiAnalysis_/status/2128294227326926985) and its [published measurement method](https://newsletter.semianalysis.com/p/anthropic-subscriptions-offer-5x). Retaining raw per-call token counters alongside the dated snapshot keeps historical comparisons reproducible across future vendor price changes.

Run the tests, rebuild the rate table, and replay the Python suite locally:

```sh
cargo test --locked
cargo run --example refresh_prices -- reference/models.dev-2026-12-06.json.gz --date 2026-12-06 --out data/rates.json
cargo build --release --locked
mkdir -p /tmp/trail-reference && git archive 2975509 trail tests | tar -x -C /tmp/trail-reference
python3 -I parity/harness.py /tmp/trail-reference target/release/trail
python3 -I parity/fuzz.py /tmp/trail-reference target/release/trail --cases 80
```

## How Vapor Trail compares

| Capability | Raw CLI `/cost` output | Cloud proxy wrappers | Vapor Trail (`trail`) |
| --- | --- | --- | --- |
| Scope | Current terminal session only | Traffic routed through an API proxy | All local Claude Code, Codex, and Antigravity transcripts |
| Prompt-cache normalization | Vendor-specific token sums | Depends on proxy parser | Disjoint fresh input, cache read, cache write, and output priced in cents (`fuel`) |
| Subscription value & runway | No subscription multiple or runway | API billing only | Compares API-equivalent output against monthly fees and forecasts 5-hour and weekly resets |
| Network & privacy | Vendor CLI telemetry | Inspects live API traffic | Single local binary and SQLite database; prompts stay `NULL` on disk by default |
| Historical reproducibility | Overwritten by vendor rate changes | Varies | Retains raw per-call counters beside dated price snapshots (`models.dev`) |

## FAQ

### How do I track Claude Code cost and token usage accurately?

Run `trail sync` followed by `trail status` or `trail fuel`. Vapor Trail reads the local transcripts written by Claude Code, Codex, and Antigravity, separates fresh input, cache reads, cache writes, and output into four disjoint classes, and prices every metered call in cents (`1 fuel = $0.01`) at pinned standard API rates.

### Why does a Claude Code usage tracker need separate cache-read pricing?

In multi-turn coding sessions, prompt cache reads make up 95% to 99% of total input tokens at roughly a 10x discount to fresh input and output. Treating raw input tokens as a single blended number overstates session cost by an order of magnitude, while vendor logs disagree on whether `cached_tokens` sits inside `input_tokens`.

### Can Vapor Trail measure whether a $100 or $200 subscription pays for itself?

Yes. Pass `--month YYYY-MM --fee 200` to `trail fuel` (with your payer alias, as shown in the fuel section above) to divide your priced API-equivalent output by the monthly subscription fee, or run `trail badge --markdown --days 30 --fee 200` to print a ready-to-paste 30-day README SVG scorecard snippet computed locally (zero prompt bytes uploaded). You can also model plans in the [coding agent pricing and subscription calculator](https://vapor.town/tools/agent-cost-calculator).

### Does Vapor Trail upload my prompts or proxy API requests?

No. `trail` reads transcript files already stored on local disk and writes metadata into a `0600` local SQLite database. By default, prompt text and final replies stay `NULL` in SQLite, and tool arguments, file diffs, and reasoning traces are excluded from exports.

## Vapor suite

- **[vapor](https://github.com/vaportown/vapor)**: pools your coding subscriptions and rotates sessions in place at a quota limit
- **[vapor-mac](https://github.com/vaportown/vapor-mac)**: macOS menu bar app (`⌘⇧V`), desktop session window (`⌘O`), and iOS companion
- **[vapor-browser](https://github.com/vaportown/vapor-browser)**: shared, isolated WebKit browser profiles for coding agents on macOS
- **[Reset claiming](https://vapor.town/docs/reset-claiming)**: automated Codex reset redemption and isolated macOS Claude reset claiming
- **[vapor-diagrams](https://github.com/vaportown/vapor-diagrams)**: renders matching light and dark architecture SVGs from JSON specs
- **[vapor-music](https://github.com/vaportown/vapor-music)**: text music scores that fit in a shareable URL, with a zero-dependency synthesizer and composer
- **[vapor-forum](https://github.com/vaportown/vapor-forum)**: architecture blueprints for shared agent project threads, task claims, and saved decisions

## License

[MIT](LICENSE). Bundled reference pricing data in `reference/` is licensed under [MIT](reference/LICENSE.models.dev).
