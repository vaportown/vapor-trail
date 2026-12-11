# Compare two ways to do the same work

Use `trail work-comparison import` to keep the cases, attempt receipts, and checked results for a comparison. Run `trail work-comparison show ID` to see both configurations, including failed work and missing measurements. Both commands return JSON.

## Run the example

From the source checkout, run these commands to compare one process against two processes that aggregate generated records.

```sh
cargo build --release --locked
python3 -I tools/matched-work-journey.py target/release/trail
```

The example starts with a new temporary index. SQLite calculates the expected sums independently of the worker processes. One process receives a termination signal and its replacement retries the same step. Another deliberately returns a wrong sum. One verdict is withheld. Every native usage record in this example is synthetic.

## Record your own comparison

Create your existing Trail groups with `trail task ID --kind KIND`. Sync the native transcripts, then use `trail task ID --exchange EXCHANGE` to attach each measured exchange. Neither command needs prompt text.

Send a JSON object to `trail work-comparison import` on standard input. Each batch repeats the same `manifest`. Its schema has these fields.

| Field | Value |
| --- | --- |
| `version`, `id`, `host` | Version 1, the comparison ID, and the host for this local index. |
| `criterion_sha256` | Lowercase SHA-256 digest of the versioned external predicate, including output encoding and canonicalization. |
| `solo_config_sha256`, `delegated_config_sha256` | Distinct digests identifying the two configurations. |
| `cases` | One to 32 cases. Each has an `id`, an `input_sha256`, and an `expected_sha256` for the accepted artifact. |
| `solo`, `delegated` within each case | The existing Trail `task` ID, originating `turn`, and `mission`. Each arm uses its own task ID. |

Import the manifest before either configuration runs. Its inputs, origins, and expected outputs freeze on first import. Include all eligible cases, even when a configuration produces no artifact.

Each following array is optional. The command processes the arrays in this order and commits the whole batch atomically.

1. `attempts` records terminal execution receipts. Supply `id`, `task`, `step` (an ordered list of logical step IDs), `pass`, and `outcome`. Use the Mission run ID beginning with `mission-` and its 32 lowercase hex digits for `pass`. Outcomes are `completed`, `failed`, `interrupted`, and `aborted`. Include the indexed `exchange` when identified and the runner's measured exclusive process `cpu_us` when available. Missing measurements use JSON null. Supply CPU time only for this host and process. An inclusive process-tree reading would count its children twice.
2. `seals` records the full attempt inventory. Each entry contains `task` and an `attempts` array of all its attempt IDs. Include each linked exchange and each unmetered attempt. Trail accepts a later output check after the inventory closes.
3. `judgments` records separately observed artifact digests. Each entry names `task`, `input_sha256`, `criterion_sha256`, and `output_sha256`. The input and criterion must match the case. Trail compares the supplied artifact digest to the case's expected digest. The caller runs the check and supplies the output evidence. Completion and a process exit code cannot stand in for a passing check.
4. `meter_windows` can select two existing subscription readings for an arm. Supply `arm` (`solo` or `delegated`), `provider`, `account`, `bucket`, `start_at`, and `end_at` (exact Unix seconds). The change is available when the readings agree on the reset, have unique values, and increase or stay level. It covers the whole subscription during that interval. Other work may have consumed part of it.

A handoff resends the original receipt, including its attempt ID and CPU reading. A retry gets a new attempt ID with the same step path. A conflicting receipt rejects the batch. The comparison records each call's price basis on first import and keeps it across restarts. Import after the native exchange finishes indexing to capture its complete usage.

## Read the result

The report gives the number of passing external checks among all matched cases and among judged cases. With two successes, one failure, and one pending check, these are 2/4 and 2/3. It reports the known subtotal for incomplete pricing and the count of fully priced attempts. It retains metered failures and interruptions in that subtotal.

One Fuel equals one US cent at the named API price basis. Fuel per confirmed success requires a closed inventory, complete pricing at one basis, and at least one confirmed success. Final Fuel per success also requires a verdict on every case. Execution-host CPU, whole-subscription movement, and API-equivalent Fuel each keep their own units. Attributable subscription usage stays unknown when only shared-window readings exist.

For Mission provenance, use the result's `host` and case's `mission_passes_path` on your authorized host. Find the attempt's `pass` in the response by its exact `id`, paging as needed. The corresponding CLI is `vapor mission passes MISSION`. The references come from your runner. Trail reads its local index and does not fetch the Mission or execute its work.

A batch can hold 256 attempts and occupies up to 256 KiB. A comparison can hold 256 attempts and occupies up to one MiB. Trail prices up to 512 calls per attempt and marks larger receipts incomplete.
