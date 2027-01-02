<!-- hraness-vapor:start -->
## Working on Vapor

Before changing Vapor, read the original project requests, full conversations, notes, and reviews you have permission to use. Keep private material local. Treat history as evidence. Give the most recent direction the most weight. State what the person wants to accomplish in their words and name any gaps in the evidence.

Question the model behind the problem. Compare different approaches with the same example, including what you can remove or reuse. Check primary sources where the choice depends on them. Coordinate with active work. Keep each fact in one place.

Prove the smallest useful change from start to finish before extending it. Try an interruption and a bad input. For a screen, use it from a fresh start at narrow and wide sizes. Check what people can see and do while data changes. Measure before and after. Lead with the result, show the evidence, and say what remains untested.
<!-- hraness-vapor:end -->

# Agent instructions (`vapor-trail`)

Vapor Trail (`vaportown/vapor-trail`) is a Rust command-line tool and library (`trail`, crate `vapor-trail`) for macOS, Linux, and Windows x86-64 under the MIT License. It indexes local Claude Code, Codex, Antigravity, and Grok Build transcripts into SQLite, prices token usage in cents (`1 fuel = $0.01`), and forecasts subscription quota runway.

## Architecture and privacy invariants

- **One self-contained binary.** `trail` compiles SQLite in (`rusqlite` with `bundled`) and embeds `data/rates.json`, `data/benchmarks.json`, and both license texts. Keep runtime dependencies few and pinned by `Cargo.lock`, and build releases with `--locked`. The musl builds use `mimalloc` as the global allocator, because musl's allocator made indexing about 1.5x slower; the `musl` CI job times both C libraries on one runner.
- **Trail 0.1 compatibility.** Version 0.2 is a port of the Python 0.1 package (last Python commit `2975509`). Keep the command-line flags, JSON output bytes, exit statuses (1 for `trail: message` failures, 2 for usage errors), and database schema compatible so Vapor and existing databases keep working. `src/py.rs` reproduces the Python behaviors the output depends on: `json.dumps` spacing and escaping, float `repr`, `round`, Neumaier `sum`, truthiness, and `str()` of JSON values.
- **Metadata-only storage by default.** For new exchanges, `trail sync` leaves prompt and final answer columns `NULL` unless you pass `--include-text`. Sync can preserve text saved by an earlier opt-in. `trail show EXCHANGE_ID --include-text` uses saved text or reads missing fields from the local transcript without saving them. Never ingest recognized inbound-mail transcripts, tool argument bodies, or intermediate reasoning traces into exported summaries, and never commit private `.sqlite3` ledgers or `exchanges` JSONL files into repositories.
- **Disjoint integer accounting.** Normalize vendor token fields into disjoint `fresh_input`, `cache_read`, `cache_write`, and `output` counts before pricing.
- **Price units.** Represent prices in integer microfuel (`1,000,000 microfuel = 1 fuel = $0.01`), computed with exact decimal arithmetic and half-up rounding.
- **Pricing coverage.** Leave cumulative deltas that cross a pricing-tier boundary with ambiguous individual request sizes unpriced (`None`).
- **Verified account attribution.** Only quota intervals bound to a verified account match train `trail forecast`. Keep unverified native quota observations separated under unassigned historical sessions, and leave stale, conflicting, or under-observed forecasts unknown.
- **Reproducible distribution.** Two release builds of one commit must produce identical bytes. CI checks this with `cmp`, for the glibc build and for both musl builds. The musl builds compile mimalloc, whose C code stamps a build date and time, so CI and the release set `SOURCE_DATE_EPOCH` to the commit's time. Today the bytes match only for the same commit on the same runner image, toolchain, and build paths. A third party cannot yet reproduce a published digest, because build paths are embedded and the Rust toolchain is not pinned.

## Names and required behaviour (`vapor-spec`)

- [`vaportown/vapor-spec`](https://github.com/vaportown/vapor-spec) defines the name of each Vapor concept and the behaviour each product must show. `.spec/` pins one commit of it. Use the glossary's words in new code, interface text, and documents: a harness is one AI subscription set up on a machine, a session is one conversation with a harness, a trail is the portable record of a session, and fuel is the normalized cost.
- CI runs the spec check on every pull request. It rejects new uses of retired names, unknown statement IDs, and changes that conflict with the pin.
- Cite the statement a change implements or tests with a marker comment. The vapor-spec README shows the form.
- Never edit `.spec/index.json` or `.spec/lock.json` by hand, and never raise a count in `.spec/ledger.json`. An exception in `.spec/repo.json` needs a reason a reviewer would accept.

<!-- claim[review.spec] -->
The pinned proposal counts the person’s text as a prompt and excludes the context Vapor adds. Expect `proposed` in the output. Check the implementation separately before describing shipped behavior.

<!-- watch[review.spec] -->
From the Trail root, use [Cumulus](https://github.com/vaportown/cumulus) 0.13 or later to read the statement and check the pin. Keep a trusted vapor-spec clone containing the locked commit at `../vapor-spec`. A local checksum alone can miss a wrong commit.

<!-- watch[review.spec] -->
```sh
cumulus spec show trail.event.vapor-text
cumulus spec check --verify-pin ../vapor-spec --diff-base origin/main
```

<!-- watch[review.spec] -->
Before pushing, also run `VAPOR_SPEC_REQUIRE_LEDGER=true VAPOR_SPEC_DIR=../vapor-spec sh ../vapor-spec/tool/ci-check.sh origin/main`. It runs the checker from the commit in `.spec/lock.json`. Stage the changed files and run `cumulus spec ledger --tighten` to record newly verified statements and lower counts. Review the ledger diff. CI rejects a missing gain or the removal of a verified statement from the base ledger.

## Verification commands

Run these before opening or updating a pull request:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
mkdir -p /tmp/trail-reference && git archive 2975509 trail tests | tar -x -C /tmp/trail-reference
python3 -I parity/harness.py /tmp/trail-reference target/release/trail
python3 -I parity/fuzz.py /tmp/trail-reference target/release/trail --cases 80
```

`parity/harness.py` replays the Python 0.1 test suite and repeats each call in the binary through the hidden `trail parity-call FUNCTION` subcommand (JSON arguments on stdin). It skips the few calls made while a test monkeypatches a Python constant; `src/index_tests.rs` covers those cases natively. `parity/fuzz.py` compares both implementations on seeded, mutated transcripts. A behavior change that intentionally departs from 0.1 needs a matching harness or fuzz exception and a note in `README.md`.

Anneal ([`google/anneal`](https://github.com/google/anneal)) was evaluated for the Vapor suite on 2026-12-09 and not adopted. Trail uses `unsafe` for `libc` and Windows API calls, which Anneal treats as unchecked FFI, and its alpha refuses the structs, strings, and dependencies that Trail's pricing and indexing code uses. The decision and the conditions for revisiting it live in [`vaportown/vapor` `AGENTS.md`](https://github.com/vaportown/vapor/blob/main/AGENTS.md#verifiers-evaluated-and-not-adopted); do not add Anneal checks here before those conditions hold.

When updating `reference/models.dev-*.json.gz`, regenerate the rate table with:

```sh
cargo run --example refresh_prices -- reference/models.dev-2026-12-13.json.gz --date 2026-12-13 --out data/rates.json
```

## Check the README and agent instructions

From the repository root, use Cumulus to find edits to instructions and their sources.

<!-- watch[review.passages] -->
```sh
cumulus affected --since origin/main --selectors
cumulus explain sync.privacy
cumulus candidates --uncovered
cumulus test
cumulus check --require-reviews --summary
```

<!-- claim[review.passages] -->
Start with the full `affected` list. Use `--changes-only` to isolate changed sources and their dependents. The filter can hide edits to instructions and reviews due by age.

Try limiting the opt-in to one folder.

<!-- watch[review.passages] -->
```sh
cumulus probe README.md --before 'locally for selected sources' \
  --after 'locally for selected sources in this folder' --json
```

<!-- watch[review.passages] -->
`probe` leaves the README untouched and exits 0. Expect only `sync.privacy` in `document` and `affected`. If you save this edit, `cumulus affected` flags `sync.privacy` even though `cumulus test` passes. CI rejects the unreviewed edit. After review, `affected` can keep listing source changes since the base.

Inspect the [source selectors](cumulus.json) and compare every affected passage with the command or test it cites. Keep dated migration history distinct from installation advice. Use synthetic transcripts and a temporary database. Never run a sync or background installer against a person's home directory for these checks.

Test both the source and the passage in [the regression cases](cumulus.tests.json). For a source selector, change the implementation. For a passage, set `"kind":"document"` and change a qualifier while keeping the quote intact. For example, reverse the warning about retained text after a rebuild. Pair each change with a nearby unrelated edit that should reopen no claims. Changing the snapshot date must break `fuel.basis`. A price change within the snapshot needs review with `"expectBroken":[]`.

Use exact paths from `git ls-files` and list every claim that should reopen, including dependents. `cumulus test` simulates the edits in memory. Inspect each passage with `cumulus chunks ID --jsonl`. Review shared prerequisites before recording decisions about their dependents.

CI requires support for every claim, with review at least every 365 days. After checking the sources and passages, write `cumulus record ID supported --evidence 'Source, revision, and observed result' > review.next.json`. Inspect the result before replacing `cumulus.reviews.json`.

### Windows reader

On a Windows x86-64 runner, run `cargo test --locked` and `cargo build --release --locked --bin trail`. Then use `python -I tools/test-standard-input.py target/release/trail.exe` and `python -I tools/test-indexed-reader.py target/release/trail.exe`. These commands use synthetic profiles on local storage. The second test checks private access, changed files, a junction, and withdrawn media. Do not use a shared folder for the index.

## Releases

Set `version` in `Cargo.toml` and `CITATION.cff` and set `date-released` to the planned UTC release date. Verify the date again before tagging. Merge to `main` and push a `vX.Y.Z` tag on that commit.

`release.yml` tests and builds `trail-x86_64-unknown-linux-gnu`, `trail-x86_64-unknown-linux-musl`, `trail-aarch64-unknown-linux-musl`, `trail-aarch64-apple-darwin`, and `trail-x86_64-pc-windows-msvc.exe`, then publishes them with `SHA256SUMS` as an immutable GitHub release. Vapor pins the per-target digests in `scripts/trail-release.sha256`. Both musl binaries must stay static: `tools/check-static-binary.sh` fails the build when one needs a program interpreter or a shared library, and `tools/smoke-linux-containers.sh` runs each on Ubuntu 22.04, Debian 12, and Alpine.

Trail stores `PARSER_REVISION` from `src/index.rs` with every source it indexes, and an older Trail refuses a source that a newer revision indexed. Vapor bundles Trail, so a release that raises the revision stops every older Vapor from syncing those sources until it updates. `release.yml` therefore compares the revision with its value at the previous release tag and stops before building when it rose, unless `parser-revision.ack` at the repository root holds the new revision on its first line and, on its second, the Vapor release that bundles a Trail able to read it (for example `Vapor 0.8.0`). Write that file only once that Vapor release exists or is ready to ship with this one. A revision that falls always fails. Pull request CI runs `tools/parser-revision-guard.py --self-test` on fixture repositories, so the guard is tested before any tag exists; run `python3 -I tools/parser-revision-guard.py --since <previous tag>` to see what a release would decide.

## Writing & documentation standards (`WRITING.md` & `STYLE.md`)

Use the [Vapor README guide](https://github.com/vaportown/.github/blob/main/README_GUIDELINES.md#keep-readmes-and-vaportown-aligned) for the opening and first example. Keep a copyable [Ask your agent](https://github.com/vaportown/.github/blob/main/DOCUMENTATION_GUIDELINES.md#offer-a-copyable-agent-prompt) request beside the manual setup steps. After a shared section changes, [update the website from the merged README](https://github.com/vaportown/vaportown/blob/main/docs/engineering/content-review.md#update-a-developer-guide).

All prose in `README.md`, documentation, CLI help strings, and pull requests must follow [`WRITING.md`](WRITING.md) and [`STYLE.md`](STYLE.md):

- **Three-altitude progressive disclosure.** Lead at Altitude 1 with the workflow problem and outcome, then step into Altitude 2 cause-and-effect mechanics. Place SQLite schema views, pricing boundaries, and calibration details in Altitude 3 (`## Verification & architecture`).
- **Sentence discipline and punctuation.** Aim for 14 to 18 words per sentence (hard ceiling: 28 words), sentence-case headings, and strict Oxford commas (`A, B, and C`).
- **Zero authored em dashes or hype.** Never write U+2014 em dashes, prose exclamation marks, all-caps emphasis, or AI-slop filler (`seamlessly`, `delve`, `landscape`, `unlock`). Avoid self-grading words (`plain`, `calm`, `honest`, `clean`, `lightweight`, `clear`, `simple`, `simply`, `just`, `completely`) and governance jargon (`exchange projection`, `bounded projection`, `unknown payer`, `admission`, `contract`).
- **People and facts.** Address the reader as `"you"`, never `"the human"`, `"the operator"`, or `"end users"`. Verify every CLI subcommand, flag, rate snapshot ID, version, and license against `src/` and `Cargo.toml`.
