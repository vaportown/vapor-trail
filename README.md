<p align="center"><a href="https://vapor.town/trail"><img src="https://vapor.town/studio-icons/trail.svg" width="80" height="80" alt="Vapor Trail"></a></p>

# Vapor Trail

Keep a priced record of your Claude Code, Codex, Antigravity, and Grok Build sessions in cents (`fuel`), and forecast how much work fits before quotas reset (one local binary, SQLite, MIT).

[Check token usage and API costs](https://vapor.town/docs/trail) · [Install Trail](#install) · [Vapor docs](https://vapor.town/docs)

## Why raw token counts mislead

Raw token totals distort what coding agents spend:

- **Cache reads can cost less.** Trail’s bundled rates for `claude-sonnet-4-6` price 1,000 fresh input tokens at 0.30 fuel and 1,000 cached reads at 0.03 fuel.
- **Cache counts depend on the transcript.** In a Codex receipt, `input_tokens` includes `cached_input_tokens`. Trail subtracts cache reads and writes to count fresh input. Claude Code reports fresh input separately.
- **Subscription bars hide remaining work.** A meter reading `35% used` hides how many refactors, reviews, or test runs fit before your 5-hour or weekly reset.

Vapor Trail separates fresh input, cache reads, cache writes, and output. It prices them in **fuel** (`1 fuel = $0.01`, or `1,000,000 microfuel`) when the rate and usage data support a price.

Run `trail` on its own or use `vapor trail` with the [complete Vapor release](https://vapor.town/trail#start).

Trail keeps transcripts local. Default indexing leaves prompt and answer fields empty for new exchanges.

## Install

<!-- claim[install.targets] -->
Download one `trail` binary for your system. Pick the target below and run the commands in an empty directory.

| System | Target |
| --- | --- |
| Apple silicon Mac | `aarch64-apple-darwin` |
| Linux on ARM64 | `aarch64-unknown-linux-musl` |
| Linux on x86-64, including Alpine, Debian 12, and Ubuntu 22.04 | `x86_64-unknown-linux-musl` |
| Linux on x86-64 with glibc 2.39 or later | `x86_64-unknown-linux-gnu` |
| Windows on x86-64 | `x86_64-pc-windows-msvc.exe` |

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

On Windows, run these commands in an empty PowerShell directory. Keep the verified executable there or place it in your personal tools folder as `trail.exe`. Trail uses bundled prices on Windows. The background installer and `refresh-prices` command require macOS or Linux.

```powershell
$repo = "vaportown/vapor-trail"
$exe = "trail-x86_64-pc-windows-msvc.exe"
$tag = gh release view --repo $repo --json tagName --jq .tagName
if ($LASTEXITCODE -ne 0) { throw "Could not read the release." }
gh release download $tag --repo $repo --pattern $exe --pattern SHA256SUMS
if ($LASTEXITCODE -ne 0) { throw "Download failed." }
foreach ($asset in @($exe, "SHA256SUMS")) {
    gh release verify-asset $tag $asset --repo $repo
    if ($LASTEXITCODE -ne 0) { throw "Verification failed for $asset." }
}
& ".\$exe" --version
```

<!-- claim[index.revision] -->
**Before sharing an index with Vapor**, run `vapor trail --version` on each host. For Trail 0.6.24, wait until each host has Vapor 0.8.24 or later and reports Trail 0.6.24 or later. This checks the copy beside the CLI. Let older daemons and sessions finish using the index before you sync.

<!-- watch[index.revision,install.schedule] -->
If a timer runs `trail sync`, keep its executable in place until every reader is ready. Replacing it changes what the next job runs even if you omit `--background`. To try Trail sooner, run a separate copy and pass `--db PATH` with a new database for each command.

<!-- watch[index.revision] -->
Trail 0.6.24 writes parser revision 8 and reads older sources again on the next sync. Trail records Claude Code API errors as failures and ignores late Codex replies that name another turn. If you indexed a file with revision 7, `trail sync --codex PATH` refreshes its results without `--rebuild`. Trail 0.6.23 and the readers bundled with Vapor 0.8.18 through 0.8.23 refuse to sync those sources after the upgrade.

The [Homebrew formula](https://github.com/vaportown/homebrew-tap/blob/main/Formula/vapor-trail.rb) can lag behind the GitHub release. Check the version before choosing this installation path.

```sh
brew info vaportown/tap/vapor-trail
brew install vaportown/tap/vapor-trail
```

<!-- claim[install.schedule] -->
On macOS and Linux, install the GitHub download to `~/.local/bin/trail` after both verification commands succeed. The installer checks the executable against the supplied digest. Pass `--prefix DIR` to choose another directory.

```sh
"./trail-$target" install --sha256 "$(awk -v f="trail-$target" '$2 == f {print $1}' SHA256SUMS)"
```

Add `--background` to schedule metadata indexing. On macOS, a LaunchAgent requests a run every 15 minutes. On Linux, the systemd user timer sets `OnStartupSec=2min` and waits 15 minutes after each run finishes. Omitting the flag leaves any previous schedule in place. On macOS, an upgrade reloads the job that Trail wrote for this executable. Otherwise, macOS can refuse its next run once and file a crash report.

Upgrading from Trail 0.1 replaces the `trail` executable in the selected prefix and keeps the database. A parser revision change can make `sync` read a source again. On macOS, let the 0.1 indexing job finish, then run `launchctl bootout gui/$(id -u)/town.vapor.trail.index` before installing with `--background`.

To give Claude Code, Codex, or Antigravity the [Trail skill](skills/vapor-trail/SKILL.md), run `npx skills add vaportown/vapor-trail`.

### Ask your agent

<!-- watch[install.targets,index.revision] -->
```text
Set up Vapor Trail from https://github.com/vaportown/vapor-trail.
Check the OS and CPU. Use vapor trail if bundled with my host,
or reuse a working standalone trail. For a fresh install, follow
the README for this platform. Verify the binary and checksum
list with the GitHub CLI before installing. Stop if verification
fails or requires me to sign in.
Run the command with --version. Then pass --db FILE status,
using a new temporary database for FILE. Expect zero exchanges.
Leave my histories, normal database, and background jobs alone.
Show the command for a manual sync and wait for my approval.
```

## Quickstart

1. Index your local Claude Code, Codex, Antigravity, and Grok Build histories.
2. Print a seven-day summary of exchanges, tool calls, and priced fuel.
3. List your five most recent exchanges.

<!-- watch[sync.privacy] -->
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

The SQLite database lives at `$XDG_DATA_HOME/vapor-trail/trail.sqlite3` (defaulting to `~/.local/share/vapor-trail/trail.sqlite3`). Set `TRAIL_DB` or pass `trail --db PATH` to use an isolated file. On Windows, choose a new folder on a fixed local drive so Trail can restrict access to your Windows login.

<!-- claim[sync.resume] -->
For line-based logs, `trail sync` checks file identity and content anchors before resuming at the saved byte offset. A sync can commit one source before it reports a failure on another. Use `--codex DIR`, `--claude DIR`, `--agy DIR`, or `--grok DIR` to limit discovery. Pass `--project example` with one explicit source to assign a project alias.

<!-- claim[grok.snapshot] -->
To check one Grok Build login with Trail 0.6.27, point Trail at its sessions folder. Substitute your profile path if you set `GROK_HOME`.

<!-- watch[grok.snapshot] -->
```sh
trail sync --grok "$HOME/.grok/agent-host/sessions"
```

<!-- claim[grok.snapshot] -->
You can also pass one session’s `meta.json`. Grok rewrites the selected branch and usage separately, so Trail reads the session again when either changes. A missing usage report leaves a pending turn. Only a completed request with a matching receipt can supply a final answer.

<!-- claim[grok.snapshot] -->
Trail reads up to 64 KiB of session metadata, 8 MiB of receipts, and 32 MiB of branch data per Grok session. Each message can be up to 4 MiB. A folder scan counts an incomplete session as unavailable and continues. Pass its `meta.json` to see the error.

## Privacy and local metadata

By default, `trail sync` stores only metadata for new exchanges. This includes the model, token counts, times, parent and worker links, completion status, tool names, and tool durations. For parallel tool calls with timing data, `trail show` reports the sum of durations and the time covered by their union. Prompt and final answer columns start as `NULL`.

Replace `EXCHANGE_ID` with an ID from `trail list`. To inspect text on this machine, use `--include-text` with `trail show`.

```sh
trail list --since 2026-12-01 --limit 10
trail show EXCHANGE_ID --include-text
trail fuel --exchange EXCHANGE_ID
trail export --format exchanges --output exchanges.jsonl
```

- **On-demand inspection.** With `--include-text`, `trail show` uses saved text when available. It can read missing text from the local transcript in memory without writing it to SQLite. For a custom location, pass `--source PATH`.
- **Explicit local opt-in.** `trail sync --include-text` saves prompts and final answers locally for selected sources. Later metadata-only runs can preserve those fields, even with `--rebuild`.
- **Private exchange exports.** By default, `trail export --format exchanges` writes metadata such as session IDs and tool names. Add `--include-text` to include saved prompts and final answers. Missing text stays `null`. Buildlog exports reject `--include-text`.
- **Mail filtering.** Trail omits exchanges it flags as mail from reports, usage totals, and exports. This source build checks final replies on every decode, including metadata-only syncs and rebuilds. A mail-related filename alone may leave a directly selected exchange visible.
- **Excluded fields.** Trail omits tool arguments, file diffs, tool outputs, and reasoning traces as separate fields. A saved prompt or answer can repeat that material. Keep private databases and `exchanges` exports outside shared repositories.

## Fuel, budgets, and subscription value

One fuel equals one US cent (`$0.01`) of API-equivalent usage (`1,000,000 microfuel`). Trail prices fresh input, cache hits, cache writes, and output at standard text rates, applying reported long cache-write lifetimes where logged and short write rates when omitted. Individual requests above a long-context threshold use the long-context rate. A Codex usage record without a model takes the model its turn context named when the record carries that turn's ID. Otherwise the call is unpriced. If a cumulative transcript delta crosses a pricing boundary and per-call size is ambiguous, that call stays unpriced in coverage counts.

<!-- claim[grok.prices] -->
For Grok Build, Trail reads xAI’s text rates from [models.dev](https://models.dev/). The [higher rate](https://docs.grok.com/developers/pricing) starts at 200,000 input tokens for Grok 4.7, including cache reads. Trail leaves a combined total at or above the boundary unpriced when the individual request sizes are missing. The bundled catalog has no Grok 5 Beta rate. Run `trail price-references --provider xai` to list the models Trail can price. On macOS and Linux, run `trail refresh-prices` to check for a newer catalog. Check `grok usage --json` for your subscription allowance.

Run `trail turn-fuel EXCHANGE_ID` to compare a finished turn with earlier turns in your local index.
Use an exchange ID from `trail list`. The JSON includes the price basis, measured microfuel, comparison count, and percentile.
Trail counts a cheaper turn as one and a tie as half when calculating the percentile.

Trail considers up to 256 preceding visible parent exchanges and joins segments of the same native Codex turn.
Only fully priced, finished turns ending before the selected turn began enter the comparison.
Trail withholds the percentile below five examples and explains missing measurements, including worker usage it cannot attribute.

Group the exchanges for one outcome, including worker runs, retries, and abandoned attempts. Use an ID from `trail list` for `EXCHANGE_ID`. Estimate the cost of similar work and compare monthly output with your subscription fee.

```sh
trail fuel
trail task docs-fix --kind docs --budget 100 --exchange EXCHANGE_ID
trail task docs-fix --outcome accepted --evidence https://github.com/ORG/REPO/pull/123
trail fuel --task docs-fix
trail estimate --kind docs --budget 100
trail fuel --account PAYER_ALIAS --month 2026-12 --fee 200
```

`trail estimate` reports sample size, observed fuel, token-class and elapsed-time percentiles, priced fuel per accepted outcome, and counts of unfinished work.

Replace `PAYER_ALIAS` with your payer alias and `200` with your monthly fee in US dollars. For that payer and UTC month, `trail fuel` divides the priced API-equivalent output by the fee.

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

[Vapor](https://github.com/vaportown/vapor) records verified quota readings in Trail. For Grok Build, use `--provider xai` with `--bucket weekly` or `--bucket monthly` to match the period shown by `grok usage --json`. To record a reading yourself, use `trail meter` or pipe JSON `{account, provider, bucket, used, reset, at, plan}` rows to `trail meter-batch`. Confirm your subscription tier with `trail plan` and test a fuel budget with `trail forecast`.

```sh
trail accounts
trail baseline
trail meter --account sample --provider openai --bucket weekly --used 35 --at 1800000000 --reset 1800200000 --plan pro
trail plan --account sample --provider openai --sku 'ChatGPT Pro 200' --at 1800000000
trail forecast --account sample --model gpt-6.2-sol --fuel 100 --as-of 1800000030
```

Codex transcripts also include native quota readings, which Trail preserves during `sync`. Sessions without a verified account match appear as unassigned historical sessions in `trail accounts`. Only account-verified intervals train a forecast (`trail bind-window` links a verified session window to its payer).

<!-- claim[quota.runway] -->
Read `resets_at` as the deadline supplied by the meter. Trail estimates when you will run out of quota. For example, take two readings in one window. If usage rises from 20% to 30% in one hour, that pace leaves seven hours before exhaustion. A reset in two hours arrives first. One reading alone gives no pace.

Within each active quota window, Trail fits quota drawdown against observed fuel. It reports measured intervals, unattributed bar movement, held-out error, remaining fuel range, active and wall-clock runway, and whether reset arrives first. Pass `trail forecast --account ACCOUNT --model MODEL --mix INPUT READ WRITE OUTPUT` to evaluate a four-class token mix. Confirming `'ChatGPT Pro 200'`, `'Claude Ultra'`, or `'Google AI Ultra 20x'` via `trail plan` adds dated ceiling comparisons (365.25-day year, linear weekly drawdown). Other confirmed tier names are recorded on the account without a published reference ceiling.

To compare what each harness delivers over time, list every verified quota window with the priced usage billed to its harness:

```sh
trail quota-windows --since 1797292800
```

Each window holds the readings of one meter that share a reset, and `--since` keeps every window whose last reading is at or after it, from its first reading. Its `priced_fuel` counts the calls billed to that harness between the first and last reading, including a subagent's calls billed through its parent session. A fork runs as its own process and counts only through its own billing windows. `unbound_calls` counts calls of the same provider in the window with no known payer, so a large count marks `priced_fuel` as a floor. The weekly, five-hour, and model-group meters of one harness cover the same calls, so add `priced_fuel` across windows of one meter only. The `complete_*` fields add up only the spans between readings in which every indexed call has a payer, so `complete_priced_fuel / complete_movement_pp` gives local fuel per meter point. Calls made on the same harness from another machine or the web move the meter without adding fuel, and each reading rounds to a whole point, so the ratio needs many points of movement.

## Read human prompts for local search

<!-- claim[history.prompts] -->
A local search host can request selected human prompts from a session you authorized for indexing. Use `session_id` and the exchange IDs from `trail list` to build a request.

```json
{"session_id":"codex:0123456789abcdef01234567","exchange_ids":["e_0123456789abcdef01234567"]}
```

```sh
trail history-documents < request.json
```

Trail locates the registered source in the standard roots. You can supply its path in the optional `source` field for custom locations. The command replays one source in memory and returns the requested human prompts on standard output. The search host must scrub text and apply its retention choices before writing search documents. Read the response locally through a pipe when prompts contain personal information.

The reply identifies the session, harness, source kind, and project alias when available. Apply each action to the document with the matching exchange ID.

- `upsert` supplies the Unix start time and the current human prompt.
- `suppress` tells the host to remove the document if the prompt is excluded or a verified source confirms its absence.
- `unavailable` tells the host to keep the previous document when the source is missing, inaccessible, changed since indexing, or ambiguous.

Recheck both previously indexed IDs and current ones to reconcile removals. If you revoke search access, the host must remove the session’s search documents. The response counts documents to update, suppress, or preserve. Send one to 64 distinct exchange IDs per request. Trail accepts up to 16 KiB per request, 128 MiB per source, and 64 KiB per returned prompt. Trail stores no turn or chapter summaries. Supply scrubbed derived summaries separately when available.

## Supply one finished turn to a summary worker

<!-- claim[summary.turn] -->
An authorized local worker can request one completed parent turn. Give it the session and the first exchange ID from the expanded indexed chapter. Use the optional `source` field for a transcript outside the standard roots.

```sh
trail summary-input < turn-selection.json
```

```json
{"session_id":"codex:0123456789abcdef01234567","exchange_id":"e_0123456789abcdef01234567"}
```

A `ready` result identifies the ordinal, previous canonical exchange, member exchange IDs, start time, source revision, and completed outcome. It includes human prompt and final reply segments from that turn in order. The worker must have separate permission to read these fields, scrub them before sending them to a permitted provider, and avoid logging the pipe. An import of prompts for search does not grant that permission.

An Antigravity turn marked `Inferred` in the activity timeline can supply a summary. Trail rereads the request and a finished planner reply without tool calls. A later tool call invalidates that reply. A new request can leave the earlier turn `Interrupted`. The completion readers skip inferred replies, and `trail turn-fuel` reports `unfinished_turn`.

Set `metadata_only` to `true` to obtain the source revision without printing either text field. A request with `expected_revision` rechecks the current source without returning its text. Publish a derived result only on `verified`. On `suppress`, withdraw derived text that used this turn. On `unavailable`, defer the job and keep the input out of the model. Trail withholds text from open, ambiguous, partial, or oversized turns. Keep the request within 16 KiB. Trail accepts sources up to 128 MiB. A text selection can include up to 32 segments and 64 KiB of combined text.

After a failure or interruption, set both `metadata_only` and `terminal_status` to `true` to obtain a revision for that position in the timeline. The reply has `action` set to `terminal` and `status` set to `Failed` or `Interrupted`. It omits the prompt, reply, and attachments. Show the status locally and keep that revision in the sequence when verifying later results. Ordinary requests for the interrupted or failed turn still return `unavailable`.

When every prompt in a finished turn is a Vapor notice, the two flags return `terminal` with status `Notice`. Keep its revision and skip the model call. Trail withholds the notice, reply, and attachments. An empty prompt alone cannot produce this status.

When combined text exceeds 64 KiB or a turn has more than 32 attachments or 32 segments, the same two flags return `action` set to `oversized` for a completed turn. Show the size limit locally and skip the model call. Keep the revision to verify later turns. It covers all the text and attachments even though the response includes neither. A status can cover up to 2,048 segments. It lists every exchange ID so the host can withdraw the summary if access changes for any member. Larger groups remain unavailable.

A segment can include an ordered `attachments` list. Each entry gives an `id`, a `kind` (image, video, audio, diagram, or document), and a `label`. A reply with attachments may have no text. Scrub labels along with the reply before sending them to the summary worker. The revision covers the captured bytes and labels. Metadata and verification responses omit the list.

Trail returns references to up to 32 distinct attachments per turn from final reply blocks, diagram fences, and completed Codex image generation calls. A terminal placeholder can accompany the original image. Trail skips tool output, local file references, and remote URLs. Neither the summary request nor the index stores a copy of the attachment bytes.

To display one attachment, send `trail summary-attachment` the same session, exchange, and optional source over a local pipe. Include the returned `source_revision` as `expected_revision` and the entry’s `id` as `attachment_id`. A `ready` response contains `source_revision`, `id`, `kind`, `media_type`, and the captured bytes in `base64`. Recheck access before each request. Treat media types as hints and validate the content before rendering. Keep bytes out of logs and model requests. If the source changes or disappears, the command withholds the bytes.

<!-- claim[summary.verify] -->
Use `trail summary-verify` before displaying previously saved summaries. Supply a session and its ordered turn revisions on standard input. The first entry must identify the session’s first turn.

```json
{"session_id":"codex:0123456789abcdef01234567","revisions":[{"exchange_id":"e_0123456789abcdef01234567","expected_revision":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}]}
```

Trail accepts up to 8,192 revisions in a request of at most 2 MiB. It checks the entire sequence against one reading of the original file. A successful check returns `{"action":"verified","count":1}` for this example. A changed turn, grouped member, or unavailable file prevents verification. The response contains no transcript text.

Price a worker's observed input, output, cache-read, and cache-write counts with `trail helper-receipt`. It reads one normalized JSON object from standard input. Supply the optional `cache_write_1h` count when known. The result uses the same price basis as `trail turn-fuel`. A missing rate or an ambiguous long-context tier leaves the amount unknown. The command calculates a price without opening an index or charging a Mission. This example returns `450000` microfuel.

```json
{"provider":"anthropic","model":"claude-sonnet-4-6","input":1000,"cache_read":0,"cache_write":0,"output":100}
```

To price several reports in one process, send `trail helper-receipt --batch` a JSON array of 1 to 192 objects like the one above. The entire input can contain up to 64 KiB. Trail returns an array of receipts in the same order. A missing price leaves that receipt’s `microfuel` at `null`. An invalid report rejects the entire batch without printing any receipts.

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

Vapor can ask a judge model to review a command or file edit. Read the recorded decisions for a session as `vapor.approval` events.

```sh
trail approvals --session SESSION_ID
```

<!-- claim[approval.text] -->
[Vapor 0.7.27](https://github.com/vaportown/vapor/blob/v0.7.27/crates/vapord/src/approvals.rs#L246-L276) sends each approval record as a one-item JSON array to `trail record-approvals --include-text`. These records can contain the command line, the client's reason, the working folder, and the judge's reason. If Trail is unavailable or the write fails, the history can have gaps.

<!-- watch[approval.text] -->
Running `trail record-approvals` without `--include-text` leaves those four fields empty for new records. Trail keeps the action kind, outcome, and times. When the record names a judge, Trail keeps its provider and model.

<!-- claim[approval.states] -->
Trail stores each approval ID and state once. Repeating a state with a different text setting leaves the first record intact. When answers conflict, `trail approvals` shows the first recorded answer, even if it arrived after the session closed. Use `--all` to read each stored state.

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

To export timing and fuel figures for the events in your local manifest, run the following command.

```sh
trail export --format buildlog --scope manifest.json --output trail.cache.json
```

This produces a scoped public export containing only approved event IDs, numeric counts, priced fuel, and timing coverage, while leaving prompts, file paths, and private session logs out. See the [Buildlog editorial guide](https://github.com/vaportown/vaportown/blob/main/buildlog/EDITORIAL.md) for the manifest format and review process.

## Limits

- **Local files only.** Trail reads local transcripts from Claude Code, Codex, Antigravity, and Grok Build. It never intercepts API traffic or uploads transcripts.
- **Forecasts require live window evidence.** Trail withholds the pace estimate after a reset, with conflicting latest readings, or without a usable interval. Readings older than one hour are stale. `forecast` never buys credits or switches accounts.
- **Ambiguous cumulative deltas stay unpriced.** If a log records only cumulative totals across a long-context boundary, Trail leaves that call unpriced and reports exact coverage (`priced_calls / calls`).
- **Antigravity account attribution.** Linking Antigravity usage to a quota forecast requires a provider account ID and a single local Antigravity enrollment.

<a id="verification--architecture"></a>
## Verification & architecture

<!-- watch[fuel.scale] -->
`trail fuel` and `trail status` add prices in integer microfuel before converting the total to cents for display. Reports can include a priced call larger than a 64-bit receipt. A receipt that cannot represent a price keeps its amount unknown.

<!-- watch[fuel.counts] -->
The CLI prints each model’s token counts as JSON integers. The Rust library uses a decimal string when a count exceeds the JSON library’s integer range. The badge divides cache reads by fresh input, cache reads, and cache writes combined.

Vapor Trail is a Rust crate (`vapor-trail`, library `vapor_trail`) that builds the `trail` binary, with SQLite compiled in. The database runs in `WAL` mode. Trail uses owner-only `0600` permissions (`umask 0077`) on macOS and Linux. Windows checks the owner and access list for the database, folder, and SQLite sidecars. Other programs can query the SQLite views `trail_exchanges`, `trail_usage`, and `trail_tools` directly. Rust callers can open a database with `vapor_trail::index::open_db(path)` and price individual usage rows in integer microfuel via `vapor_trail::pricing::price_call(&row)`.

Version 0.2 replaced the Python 0.1 package with this port while keeping its command-line interface, JSON output, exit statuses, and database format. Two differential checks run on every pull request against the last Python release (commit `2975509`):

- **Reference suite replay.** `parity/harness.py` runs the Python test suite and repeats every call it makes in the Rust binary against a snapshot of the same database. It compares the JSON byte for byte, the exit status, and every table row with its SQLite storage class, and reports any change in error text.
- **Differential fuzzing.** `parity/fuzz.py` writes seeded Claude Code, Codex, and Antigravity transcripts with mutated fields, garbage lines, and partial appends. Both implementations index them step by step, then answer the same meter, forecast, task, and export commands.

The compatibility suite checks these differences against the original Python implementation. Both checks first replay a fixture for each expected difference in `parity/departures.py`.

- **Grok usage.** The `trail_usage` view assigns Grok Build receipts to `xai` and counts the same request and model once across copies. The [Grok Build reader](#quickstart) leaves Vapor’s resume and recap instructions out of prompt history.
- **Codex usage without a model.** A per-response usage record that names no model takes the model of the current turn context when it carries that turn's ID. Any other record without a model is unpriced, and so is one for a turn whose contexts named different models.
- **Late Codex events.** Replies, tool activity, completions, and aborts that name another turn leave the current exchange unchanged. A delayed tool result can close its original call when the turn and call IDs match. Missing, null, or empty turn IDs still refer to the current exchange. Trail ignores activity with other non-text IDs.
- **Worker handback.** A Claude Code worker that calls `SubagentHandback` or `StructuredOutput` completes its exchange. A later message from that worker, or an error result for that call, reopens it. A message with neither a message ID nor a request ID always counts as a later message.
- **Prompts that Vapor writes.** Vapor's continuation prompt after a rotation or a harness switch, its handoff prompt with recent screen output, the sentence it types to retry an interrupted turn, single-line status or peer notices prefixed with `Vapor: ` or `/btw Vapor: `, automatic approval judge prompts, and a Mission pass prompt each open an exchange, as any prompt does. The owner's instructions in a Mission pass prompt count as your words, and the rest of these prompts counts as none. Trail recognizes a prompt only in the whole shape Vapor writes, so your own prompt that begins with the same words counts in full.
- **Harness-injected envelopes.** Codex daemon-recovery envelopes (`<codex_internal_context>`), Claude Code local shell-escape markers (`<bash-input>`, `<bash-stdout>`, and `<bash-stderr>`) and standalone interrupt markers (`[Request interrupted by user]` or `[Request interrupted by user for tool use]`), and Antigravity's no-tool continuation nudge do not open exchanges. Model calls that follow stay in the active exchange.
- **Claude Code forked history.** Rows carrying a `forkedFrom` field are copies of an ancestor session and are skipped so neither their prompts nor their usage count twice. Rows written after the fork omit `forkedFrom` and index as usual.
- **Claude Code API errors.** Assistant rows with a truthy `isApiErrorMessage` or `error`, or model `<synthetic>`, record as `failed` and never store error text as a final reply.
- **Price basis for settled Mission work.** A successful `trail mission-receipt` includes `basis`, the price table used to compute its `microfuel`.
- **Corrected Mission usage.** In this source build, `trail mission-receipt` reads the indexed bytes of each parent and worker transcript on every call, including with `--live`. Trail compares line-based logs with a SHA-256 digest in the cursor. If the digest differs or is missing, Trail decodes that source again. For Grok Build, Trail verifies the selected branch and usage together on every Mission reading.
- **Final replies.** Metadata and text indexes apply the same mail filter to final replies. Checking a reply leaves text storage off unless you opted in.
- **Spend during a Mission pass.** Run `trail mission-receipt --live` with the same input to include usage already reported in open turns. A successful reading gives `observed_microfuel` and `basis`. Missing workers or unpriced calls leave the amount null with a reason. Readings can change and never settle the pass. Use the ordinary receipt after the pass finishes.
- **Reasons beside a null Mission receipt.** `trail mission-receipt` prints `{"microfuel": null, "reason": NAME}` when it cannot settle. The reason is the first check that fails, in this order: each source in manifest order (its path, including a Claude Code session's `subagents` folder, before Trail reads the file), the session family, the exchanges, the workers the sessions started, and the calls.

Trail 0.2.1 and earlier have none of these departures. Trail 0.3.0 raised the parser revision from 4 to 5, so a database indexed at revision 4 re-reads its sources on the next `sync`.

The schema version is 5.

Inputs that Python's JSON module accepts but Rust rejects stay errors: `NaN` and `Infinity` literals, lone UTF-16 surrogates, and nesting deeper than 128 levels. Integers beyond 64 bits are read as floating-point numbers. The argument parser also differs at the edges: option values that begin with `-` and contain a space, and numbers written with non-ASCII digits, are usage errors (exit status 2).

The bundled price snapshot is `models.dev/2026-12-13/standard-text-v1`. The archive and its MIT notice live under `reference/`. A priced receipt keeps that ID in `basis` when all selected rates match the bundle. When a cache adds a model or changes its rates, Trail appends `+sha256:` and a digest of the selected differences. A Mission counts each changed provider and model once, even across repeated calls. Compare `basis` on a forecast and its receipt to detect a rate change. Antigravity model and effort identifiers follow [Google's model guide](https://antigravity.google/docs/models/), and the bundled December 3, 2026 subscription ceiling baselines (`trail baseline`) cite [SemiAnalysis](https://x.com/SemiAnalysis_/status/2128294227326926985) and its [published measurement method](https://newsletter.semianalysis.com/p/anthropic-subscriptions-offer-5x). Retaining raw per-call token counters alongside the dated snapshot keeps historical comparisons reproducible across future vendor price changes.

Run the tests, rebuild the rate table, and replay the Python suite locally:

```sh
cargo test --locked
cargo run --example refresh_prices -- reference/models.dev-2026-12-13.json.gz --date 2026-12-13 --out data/rates.json
cargo build --release --locked
mkdir -p /tmp/trail-reference && git archive 2975509 trail tests | tar -x -C /tmp/trail-reference
python3 -I parity/harness.py /tmp/trail-reference target/release/trail
python3 -I parity/fuzz.py /tmp/trail-reference target/release/trail --cases 80
```

## How Vapor Trail compares

| Capability | Raw CLI `/cost` output | Cloud proxy wrappers | Vapor Trail (`trail`) |
| --- | --- | --- | --- |
| Scope | Current terminal session only | Traffic routed through an API proxy | Local Claude Code, Codex, Antigravity, and Grok Build transcripts |
| Prompt-cache normalization | Vendor-specific token sums | Depends on proxy parser | Disjoint fresh input, cache read, cache write, and output priced in cents (`fuel`) |
| Subscription value & runway | No subscription multiple or runway | API billing only | Compares API-equivalent output against monthly fees and forecasts remaining work in 5-hour and weekly quota windows |
| Network & privacy | Vendor CLI telemetry | Inspects live API traffic | New exchanges use metadata only by default. Text saved during opt-in can persist. |
| Historical reproducibility | Overwritten by vendor rate changes | Varies | Retains token counts beside dated models.dev prices |

## FAQ

### How do I track Claude Code cost and token usage accurately?

Run `trail sync` followed by `trail status` or `trail fuel`. Vapor Trail separates fresh input, cache reads, cache writes, and output. It reports prices in cents (`1 fuel = $0.01`) and shows how many metered calls it could price. A missing rate or ambiguous pricing tier can leave a call unpriced.

### Why does a Claude Code usage tracker need separate cache-read pricing?

A single input price can overstate what a session costs. With the bundled `claude-sonnet-4-6` rates, fresh input costs ten times as much as a cache read. Trail separates the counts before applying those rates.

### Can Vapor Trail measure whether a $100 or $200 subscription pays for itself?

Yes. Pass `--month YYYY-MM --fee 200` to `trail fuel` (with your payer alias, as shown in the fuel section above) to divide your priced API-equivalent output by the monthly subscription fee, or run `trail badge --markdown --days 30 --fee 200` to print a ready-to-paste 30-day README SVG scorecard snippet computed locally (zero prompt bytes uploaded).

### Does Vapor Trail upload my prompts or proxy API requests?

No. `trail` reads local transcripts and writes metadata to an owner-only SQLite database. By default, new exchanges have `NULL` prompt and final answer fields. Running a default sync after `--include-text` can preserve text you saved earlier.

Keep [exchange exports](#privacy-and-local-metadata) private. With `--include-text`, an export can include a saved answer that quotes a tool’s output.

## Other Vapor tools

- [Vapor](https://vapor.town/) shows the remaining usage on a login. [Check the reset time](https://vapor.town/docs#usage) alongside Trail’s estimate.
- [Vapor Browser](https://vapor.town/browser) gives coding agents separate WebKit profiles on macOS.
- [Vapor Field](https://vapor.town/field) records who is working on a file and what they decided.
- [Vapor Grid](https://vapor.town/grid) queues builds across terminals and can run checks on a second Mac.

## License

[MIT](LICENSE). Bundled reference pricing data in `reference/` is licensed under [MIT](reference/LICENSE.models.dev).
