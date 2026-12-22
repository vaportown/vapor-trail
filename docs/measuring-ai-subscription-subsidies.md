# What coding agent transcripts hide about token costs and quotas

> A token count can include cached input. Follow one exchange through Vapor Trail to estimate its API cost and compare it with remaining quota.

Published 2026-12-06. Vapor engineering used AI to draft this article. AI editorial review by Codex (GPT-6). Sources reviewed on 2026-12-13.

A week’s quota is 38% used. Can you spend another 60 cents’ worth of model calls before the reset?

The meter gives you a percentage. A transcript gives you token counts. To get from one to the other, you need to know which calls the subscription paid for and how the meter moved while they ran.

Here’s a case you can reproduce with [Vapor Trail](https://github.com/vaportown/vapor-trail/tree/v0.6.6). Four calls add up to 3.92 cents at standard API rates. The meter moves three percentage points. Even if you know who paid for every call, one minute of evidence is a poor basis for planning the rest of the week.

## Read the two input counters

A model can reuse part of a previous request. That part can cost less than a new prompt of the same length.

> **Note (Cache read):** A cache hit tells you that the provider reused input. The model can produce a different answer.

The [sample transcript](examples/search-retry.jsonl) records a failed search test and a successful retry. On the first model call, Claude reports 2,000 input tokens and 8,000 cache reads. How large was the input?

| Usage format | Input field | Cache reads | Fresh input | Total input |
| --- | ---: | ---: | ---: | ---: |
| [Anthropic](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) | 2,000 | 8,000 | 2,000 | 10,000 |
| [OpenAI](https://developers.openai.com/api/docs/guides/prompt-caching) | 10,000 | 8,000 | 2,000 | 10,000 |

The second row expresses the same token mix in a different format. Anthropic lists cache reads alongside input. OpenAI reports cached tokens within input. If you add the two numbers on the OpenAI row, you count 8,000 tokens twice. Neither example has cache writes.

Trail puts each token in one of four columns. It keeps fresh input, cache reads, cache writes, and output separate until it knows the price of each.

## Price all four calls

Trail uses one US cent of API-equivalent cost as its unit of **fuel**. You can compare work across models at a common set of rates.

> **Note (Fuel):** The rate table is dated. Save its identifier with a comparison so a change in list price doesn’t look like a change in usage.

Each attempt has two model calls. One requests a shell command. The next reads the result and answers the user. Both attempts have the same token counts in this example.

| Across both attempts | Tokens | USD per million | Cost in cents |
| --- | ---: | ---: | ---: |
| Fresh input | 5,000 | $4.00 | 2.00 |
| Cache reads | 36,000 | $0.20 | 0.72 |
| Cache writes | 0 | $5.00 | 0.00 |
| Output | 600 | $20.00 | 1.20 |
| Total | 41,600 | | 3.92 |

The rates come from Trail’s [December 6 table for Claude Opus 5.5](https://github.com/vaportown/vapor-trail/blob/v0.6.6/data/rates.json). The write row uses the short lifetime. The model, service tier, context length, and cache lifetime can matter on other requests. Price individual calls before adding them if a rate depends on request size.

Charging all 41,000 input tokens as fresh would bring the estimate to 17.60 cents. Even a tally with exactly the right token count can lead you to budget more than four times the measured amount.

## Index the same file twice

An exchange starts with a request and includes the work that answered it. A retry can start a new exchange even when the command is identical.

> **Note (Exchange):** This sample has two requests. An agent can also retry a command on its own, within the first exchange.

With the [Vapor CLI](https://vapor.town/#install) on macOS or Linux, run this block in a shell. The subshell keeps the temporary database separate from your usual Trail index.

```sh
(
  set -e
  work=$(mktemp -d)
  export TRAIL_DB="$work/example.db"
  curl -fsSL https://raw.githubusercontent.com/vaportown/vapor-trail/main/docs/examples/search-retry.jsonl -o "$work/test.jsonl"
  vapor trail sync --claude "$work/test.jsonl"
  vapor trail sync --claude "$work/test.jsonl"
  vapor trail status --since 2026-12-06 --json
)
```

Trail 0.6.6 indexes one file on the first pass. The next pass reports `"unchanged": 1` and `"bytes_processed": 0`. Look for these fields in the last line.

```json
{"exchanges":2,"calls":4,"priced_calls":4,"priced_fuel":3.92,"account_bound_calls":0}
```

That’s an excerpt. A second scan of the same file added no calls. A second execution of the command did. Trail’s [indexer](https://github.com/vaportown/vapor-trail/blob/v0.6.6/src/index.rs) tracks the source path, file identity, and how far it read. This test says nothing about two exports with rewritten message IDs.

The last zero matters. Trail priced every call, but none was matched to a payer. If three people share a workstation, assigning every log on it to one person can give you an impressive and meaningless return on their subscription.

## Make a prediction and test it on later calls

To make a forecast, Trail needs a series of readings from the same subscription and quota window. A reset breaks that series.

> **Note (Observation):** The remaining percentage belongs to the time of the last observation. A second machine can spend part of it before the next reading.

For a controlled experiment, repeat the four calls once a minute. Give each attempt its own message IDs. Start an invented weekly meter at 35% used and move it up three percentage points each minute. Keep the reset time fixed.

Save [quota-window.mjs](examples/quota-window.mjs) and [search-retry.jsonl](examples/search-retry.jsonl) in the same folder. Read the script, then run it with Node.js 22 or later and Vapor on your path.

```sh
node quota-window.mjs
```

The script uses `vapor trail meter` to record synthetic readings in a temporary index. The first forecast has no payer. The script then assigns the sample to one invented payer and asks `vapor trail forecast` about a 60-fuel job.

| Evidence | Remaining | Intervals used | Later predictions tested | Estimated fuel left | Fits 60? |
| --- | ---: | ---: | ---: | --- | --- |
| Unknown payer | 62% | 0 | 0 | Unknown | Unknown |
| One minute with a payer | 62% | 1 | 0 | Unknown | Unknown |
| Three minutes | 56% | 3 | 0 | 71.87 to 74.48 | Unknown |
| Six minutes | 47% | 6 | 3 | 60.11 to 62.72 | Yes |

At minute three, Trail has enough evidence to estimate a range. It hasn’t tested a prediction yet. At minute four it can use the first three intervals to predict the fourth, then compare the prediction with the meter. At minute six it has done that three times.

The arithmetic is visible because the workload never changes. Each percentage point buys 3.92 ÷ 3 fuel in this example. For a display reading of 47% remaining, Trail allows a point on either side. Multiply 46 and 48 by 3.92 ÷ 3 to recover both ends of the range.

### Change the workload halfway through

In the script, change `35 + 3 * n` to `35 + 3 * n + (n > 3 ? 6 : 0)`. That adds an unexplained jump after the third interval. With 41% left, the estimate falls to 26.13 to 54.88 fuel. The same 60-fuel request gets a **no**. The four local calls haven’t changed, but Trail sees the extra movement in an interval that includes those calls. It reports zero unattributed points. Even that zero can’t rule out a second machine.

In the [0.6.6 forecast code](https://github.com/vaportown/vapor-trail/blob/v0.6.6/src/quota.rs), the estimate uses recent ratios of percentage points to fuel. For a shared window with capacity left, a fit decision requires at least three later predictions, at least 60% coverage of the observed changes, and at most a quarter of the movement unattributed. A reading older than an hour or past its reset is stale. These are Trail’s rules for withholding an estimate. The provider sets the limit.

## Compare the right month with the right fee

A transcript can tell you what it would cost to buy the recorded calls at API rates. Your receipt tells you what you paid.

> **Note (Coverage):** When a price is missing, the call stays in the count. A total for 38 priced calls out of 40 excludes two unknown amounts.

Return to your usual shell to measure your own work. Index your local sessions and list the quota meters on this machine.

```sh Find a payer
vapor trail --version
vapor trail sync
vapor trail status
vapor trail accounts
```

Find your subscription in `meters`. Replace `work-claude` with its `account` value. If the list is empty or the ID is missing, continue only if you can verify the payer another way.

Compare the priced calls for a complete UTC month with the fee for that month. Substitute your month and fee below. This example uses a hypothetical monthly fee of $200.

```sh
vapor trail fuel --account work-claude --month 2026-11 --fee 200
```

Suppose November’s calls add up to 80,000 fuel. That’s $800 at the selected rates, or four times the fee. Did you save $600? Only if you would have bought those same calls at those prices. Did the provider subsidize you by $600? You’d need its costs to answer that question.

For a weekly meter, compare two readings within a single reset period. Report the coverage alongside that ratio. Missing rates, work on another device, unassigned calls, and a billing cycle that starts midmonth all change what it means. Trail’s month is a UTC calendar month.

## Which record would settle the question?

Choose the record that can answer your question before installing another collector.

| What you need | Tool and record | Better than Vapor at |
| --- | --- | --- |
| Resume a session on a second machine | [Atuin Threads](https://docs.atuin.sh/latest/ai/threads/) and shell history | Finding conversations alongside commands |
| Reuse a trajectory | [Letta Trajectory](https://github.com/letta-ai/trajectory) and converted messages | Moving a run between model formats |
| Recover a decision from Git | [Entire](https://github.com/entireio/cli) and checkpoints | Connecting a conversation to a commit |
| Show a reviewer the transcript | [claude-code-transcripts](https://github.com/simonw/claude-code-transcripts) and HTML | Publishing a browsable Claude conversation after redaction |
| Check a day or a reset time | [ccusage](https://ccusage.com/guide/daily-reports) and [CodexBar](https://github.com/steipete/CodexBar) | Getting a daily breakdown or watching multiple providers from a menu bar |
| Find a slow request in your application | [Langfuse](https://langfuse.com/docs/observability/overview) and spans | Following a request through instrumented code |

## Before starting the next job

Look at the provider’s current window and reset time. If Trail can match that subscription to enough priced work, compare the next job with the lower end of its range. Check each applicable window. A weekly allowance can outlast a shorter limit.

When the result is unknown, the most useful next measurement is often a pair of readings around a job you understand, with the same subscription idle on other machines. You can learn more from that one interval than from another month of unassigned token counts.
