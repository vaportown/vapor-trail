# Agent instructions (`vapor-trail`)

Vapor Trail (`vaportown/vapor-trail`) is a zero-dependency Python 3.9+ CLI and library (`trail`) for macOS and Linux under the MIT License. It indexes local Claude Code, Codex, and Antigravity transcripts into SQLite, prices token usage in cents (`1 fuel = $0.01`), and forecasts subscription quota runway.

## Architecture and privacy invariants

- **Standard library only (`Python >= 3.9`).** Keep runtime code in `trail/` and build scripts in `tools/` free of third-party dependencies so `vapor-trail.pyz` executes anywhere with `python3 -I`.
- **Metadata-only storage by default.** `trail sync` must leave prompt and final answer columns `NULL` unless `--include-text` is explicitly passed. `trail show <id> --include-text` parses the local source file on demand without persisting text to SQLite. Never ingest recognized inbound-mail transcripts, tool argument bodies, or intermediate reasoning traces into exported summaries, and never commit private `.sqlite3` ledgers or `exchanges` JSONL files into repositories.
- **Disjoint integer accounting.** Normalize vendor token fields into disjoint `fresh_input`, `cache_read`, `cache_write`, and `output` counts before pricing. Represent prices in integer microfuel (`1,000,000 microfuel = 1 fuel = $0.01`). Leave cumulative deltas that cross a pricing-tier boundary with ambiguous individual request sizes unpriced (`None`) rather than guessing.
- **Verified account attribution.** Only quota intervals bound to a verified account match train `trail forecast`. Keep unverified native quota observations separated under unassigned historical sessions, and leave stale, conflicting, or under-observed forecasts unknown.
- **Deterministic distribution.** `tools/package.py` writes `ZIP_STORED` entries with fixed `2026-01-01` timestamps, Unix modes, and bundled `LICENSE` and `LICENSE.models.dev` files. Repeated builds of one commit produce identical SHA-256 digests.

## Verification commands

Run the full unit test suite and verify byte-identical `.pyz` packaging before opening or updating a pull request:

```sh
python3 -m unittest discover -s tests -v
python3 tools/package.py dist/vapor-trail.pyz
python3 tools/package.py dist/repeat.pyz
cmp dist/vapor-trail.pyz dist/repeat.pyz
python3 -I dist/vapor-trail.pyz --version
```

Remove untracked `dist/` artifacts before committing. When updating `reference/models.dev-*.json.gz`, regenerate `trail/rates.json` with:

```sh
python3 tools/refresh_prices.py reference/models.dev-2026-12-06.json.gz --date 2026-12-06 --out trail/rates.json
```

## Writing & documentation standards (`WRITING.md` & `STYLE.md`)

All prose in `README.md`, documentation, CLI help strings, and pull requests must follow [`WRITING.md`](WRITING.md) and [`STYLE.md`](STYLE.md):

- **Three-altitude progressive disclosure.** Lead at Altitude 1 with the workflow problem and outcome, then step into Altitude 2 cause-and-effect mechanics. Place SQLite schema views, pricing boundaries, and calibration details in Altitude 3 (`## Verification & architecture`).
- **Sentence discipline and punctuation.** Aim for 14 to 18 words per sentence (hard ceiling: 28 words), sentence-case headings, and strict Oxford commas (`A, B, and C`).
- **Zero authored em dashes or hype.** Never write U+2014 em dashes, prose exclamation marks, all-caps emphasis, or AI-slop filler (`seamlessly`, `delve`, `landscape`, `unlock`). Avoid self-grading words (`plain`, `calm`, `honest`, `clean`, `lightweight`, `clear`, `simple`, `simply`, `just`, `completely`) and governance jargon (`exchange projection`, `bounded projection`, `unknown payer`, `admission`, `contract`).
- **People and facts.** Address the reader as `"you"`, never `"the human"`, `"the operator"`, or `"end users"`. Verify every CLI subcommand, flag, rate snapshot ID, version, and license against `trail/` and `pyproject.toml`.
