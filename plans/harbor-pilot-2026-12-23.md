# Oxen Harness pilot · December 23, 2026

**Source correction.** The original table below uses the 437 peer trials
visible in the trajectory search. The [updated explorer](../benchmarks/explorer/README.md#snapshot-provenance)
uses the release's 450 scored attempts, including reused trials. With that
complete peer set the repeat places **8th of 26** on six tasks. Oxen's 17/18
and 91.7% are unchanged. The following ranks document the historical CSV.

## Fresh run after the fixes

**Oxen passed 17 of 18 trials and placed 7th of 26 locally.** The score
rose from 75.0% to 91.7% on this six-task slice. The sole failure was in
HTTPX. Both suites have equal weight, so the 5/6 DeepSWE result matters as
much as the 12/12 Terminal-Bench result. The raw pass fraction is 94.4%.

| Matched build | Terminal-Bench | DeepSWE | Suite mean | Reference USD / trial | Local position |
| --- | ---: | ---: | ---: | ---: | ---: |
| Previous Oxen | 12/12 | 1/2 | 75.0% | $0.04389 | 19/26 |
| Latest Oxen | 12/12 | 5/6 | 91.7% | $0.05258 | 7/26 |

Each ranking compares one Oxen build with the same 25 public peers in
[Oxen Bench](../benchmarks/explorer/README.md). Copilot CLI also scored
91.7% and placed sixth on lower cost ($0.04230). Claude Code scored 87.5%
at $0.03500 and Goose scored 79.2% at $0.03605. All six entries above Oxen
cost less per trial. Oxen remains off the score versus cost Pareto frontier.

| Task | Previous | Latest | Latest reference USD / trial |
| --- | ---: | ---: | ---: |
| Async cancellation | 3/3 | 3/3 | $0.02143 |
| Log date extraction | 3/3 | 3/3 | $0.02294 |
| Log summary by date | 3/3 | 3/3 | $0.00199 |
| Multi-source data merge | 3/3 | 3/3 | $0.00392 |
| HTTPX streaming JSON | 0/1 | 2/3 | $0.04512 |
| TOML table conversions | 1/1 | 3/3 | $0.14006 |

**Where to focus next.** TOML accounts for 97% of the net increase in
weighted cost. Its mean reference cost grew from $0.10639 to $0.14006.
Examine repeated checks on this task before reducing verification across
all tasks. The comparison has only one previous TOML sample. Across all
tasks, weighted output rose from 51,909 to 57,375 tokens per trial and
weighted reference cost rose 19.8%.

HTTPX trial `Y5pJMrZ` passed 106/108 new and 1,404/1,404 existing checks.
The patch buffered the response and tracked consumption for JSON alone.
In an independent replay, a second JSON iteration raised `StreamConsumed`,
but byte and text readers could still read the cached body. Trials
`QtFd6Wj` and `yyXTvLz` passed all 1,512 checks each. All three patches
passed both independent cleanup tests and all 580 JSON comparisons after
grading. The replay case exercises a separate requirement.

**Run conditions.** The [18 new trials](../benchmarks/harbor/repeat.csv)
used the same six tasks, DeepSeek V4.1 Flash at low effort, Harbor 0.31.0
and the original verifiers. Each attempt started from scratch with the same
Linux binary, up to three trials at a time. The checkout was `52ab90a`.
Production code was unchanged from `bfc46a3`. No repair prompts, extra test
inputs or saved patches were supplied. Every attempt was graded and counted.
The meter and CLI agreed on all token totals. Estimated Oxen.ai spend was
**$2.20** for 848 successful requests, with no rate limits. Cached input was
99.33% of 81,730,953 prompt tokens. Output totaled 801,755 tokens.

This is a development set with prior exposure, few attempts and different
provider conditions from the original pilot. It cannot isolate the effect of
the changes or establish a public rank. Submission remains on hold.

## Original pilot

The candidate matched the baseline's 75% suite-weighted
score at about one third of the normalized cost. It passed all 12 terminal
attempts and one of two repository attempts. The HTTPX failure repeated
across builds. Goose averaged 79.2% with lower token costs on the same
tasks. These data support an efficiency improvement. They give little
evidence for a change in task success.

### Original matched results

The two suites each receive half the weight. A raw count of 13/14 overweights
the four terminal tasks because each had three attempts. There was only one
candidate attempt per repository task. Treat small differences between
harnesses as inconclusive.

| Harness | Passed | Terminal-Bench | DeepSWE | Suite mean | Reference USD per trial |
| --- | ---: | ---: | ---: | ---: | ---: |
| Oxen baseline | 15/18 | 100% | 50% | 75.0% | $0.13163 |
| Oxen candidate | 13/14 | 100% | 50% | 75.0% | $0.04389 |
| Goose | 15/17 | 100% | 58.3% | 79.2% | $0.03605 |
| Oppi | 15/17 | 100% | 58.3% | 79.2% | $0.04581 |
| Codex | 14/18 | 100% | 33.3% | 66.7% | $0.04193 |
| Claude Code | 14/15 | 100% | 75% | 87.5% | $0.03500 |

Average output fell from 173,655 to 51,909 tokens using the same weights.
The candidate's reference cost was 66.7% below the baseline and 21.8% above
Goose. The host meter estimated **$6.55** for all 48 paid local trials,
including experiments. The 48 sets of prompt, cached and output token totals
matched the CLI's reports. The provider returned 229 rate-limit responses
across 2,248 requests. One exploratory trial exhausted retries and received
a zero. No results or release assets were submitted.

## Terminal tasks

Each Oxen build had three independent attempts per task. All 12 passed on
each build. The estimated Oxen.ai total fell from $0.883 to $0.291. Total
output fell 68.3%. Cached tokens accounted for 95.5% of input on the baseline
and 97.2% on the candidate. Separate timing, provider load and cache warmth
can affect both measurements.

| Harness | Passed | Mean output tokens | Reference USD per trial |
| --- | ---: | ---: | ---: |
| Oxen baseline | 12/12 | 41,168 | $0.02705 |
| Oxen candidate | 12/12 | 13,065 | $0.00881 |
| Goose | 12/12 | 8,398 | $0.00611 |
| Codex | 12/12 | 9,103 | $0.00676 |
| Oppi | 12/12 | 16,085 | $0.01142 |
| Claude Code | 10/10 | 9,257 | $0.00762 |

The candidate's mean reference cost is 67.4% below baseline and 44% above
Goose. One long regex call generated 196,929 tokens. The difference remains
visible in the medians. These are all output-token observations, sorted
within each group.

| Terminal-Bench 2.1 task | Baseline | Candidate |
| --- | ---: | ---: |
| cancel-async-tasks | 34,637 / 57,689 / 70,853 | 18,521 / 24,480 / 30,093 |
| log-summary-date-ranges | 1,649 / 2,087 / 2,477 | 1,857 / 1,965 / 3,187 |
| multi-source-data-merger | 2,525 / 3,751 / 4,231 | 2,926 / 2,964 / 2,986 |
| regex-log | 44,512 / 46,840 / 222,765 | 16,318 / 25,663 / 25,817 |

On the date-range task the candidate used more tokens on average. Gains were
concentrated on the two expensive tasks. The public Goose traces also show
shorter tool sequences there. In the baseline, repeated verification and
rewrites continued after successful local checks.

## What changed

- `oxen` is the local build at `62503c5` with the original coding prompt and
  the new ATIF exporter. `candidate` is `a13b586` for the first attempt per
  task and `16487e9` for two additional terminal attempts. The latter also
  prevents stale continuation data when a model reuses a call ID.
- The candidate accepts `content` as an alias for `contents` on `write_file`
  before approval. Conflicting values are rejected. In the candidate HTTPX
  trace this handled an 8,730-byte write directly. The repeated full-file
  generations in the original traces made this a worthwhile fix.
- The candidate returns DeepSeek's tool continuation to the same model in
  the current turn. A 512 KiB limit and remaining prompt space bound the
  data. No continuation text is stored in history or ATIF. The change
  follows the [tool-call protocol](https://api-docs.deepseek.com/guides/thinking_mode/).
  The combined candidate changes and small sample do not establish a
  separate effect size for each change.
- `short-prompt` was a discarded experiment with an explicit instruction to
  finish once requirements and checks were satisfied. It cost $0.00872 per
  trial at reference rates but scored 11/12. One cancellation run lost
  cleanup behavior. The original prompt remains in the candidate.
- `wire-probe` was an exploratory in-memory meter experiment on the two
  expensive terminal tasks and both repository tasks. It passed 3/4.
  HTTPX passed once, then failed in the independent Rust candidate trial.
  Repeated provider rate limits interrupted the TOML attempt before a patch
  was committed. It received a valid zero. Neither experimental set is
  pooled with the baseline or candidate.

In an offline replay of all ten baseline writes using the singular field,
the original build rejected all ten and the polished build wrote every
payload byte for byte (146,130 bytes total). Replay used fresh destination
paths in isolated containers and synthetic follow-up replies. This isolates
the argument-handling fix from task success.

## Repository tasks

| DeepSWE task | Baseline | Candidate | Goose | Oppi | Codex | Claude Code |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| httpx-streaming-json-iteration | 0/3 | 0/1 | 1/2 | 1/2 | 1/3 | 1/2 |
| tomlkit-toml-table-converters | 3/3 | 1/1 | 2/3 | 2/3 | 1/3 | 3/3 |

**HTTPX is the clearest reason to hold.** All three baseline patches passed
107 of 108 new checks and all 1,404 existing ones. The same Trio cleanup
case failed every time. The candidate passed 105 new checks and all 1,404
existing ones. Failures involved closing streams after invalid input across
asynchronous backends and line-delimited JSON. The candidate used 61,799
output tokens versus 210,674 on average for the baseline. The lower cost
came with incomplete behavior. Use unrelated cases involving errors, resource
cleanup and multiple runtimes to evaluate a general improvement. Keep verifier
details out of the system prompt.

**TOML passed on the candidate.** It passed 60 new checks and preserved all
964 existing checks. It used 119,707 output tokens. Each baseline attempt
used more than 340,000. A single candidate pass gives little evidence of
repeatability. Several requests hit rate limits as contexts grew, so the next
repository pilot should run with lower concurrency.

## Follow-up on the six graded failures

The original CSV stays fixed. These follow-ups use the original task inputs,
model, effort and local Harbor verifiers in fresh containers. They are
development runs on known failures and do not change the pilot score.

| Trial | Evidence from the saved run |
| --- | --- |
| HTTPX `b2EcQCt` | A decode exception bypassed normal exhaustion. The response stayed open in both async runtimes and in a synchronous line-oriented case. |
| HTTPX `ZXY2Tyr` | The response closed but the underlying raw iterator was left to be finalized by the runtime. Trio reported a resource warning. |
| HTTPX `iQweasU` | The same Trio warning failed a single check despite full line coverage of the new module. |
| HTTPX `XERtNCQ` | The response closed in a finally block but two nested generators still emitted warnings. |
| Cancellation `MdxBZMt` | The demonstration printed during cleanup. A second cancellation could interrupt cleanup that awaited other work. |
| TOML `btBMq2p` | The agent had made edits when six consecutive 429s ended the turn. No patch had been committed for the verifier. |

Two additional checks ran outside the agent. The first consumed a valid
record followed by malformed data and more unread bytes, checking immediate
upstream closure with warnings promoted to errors. It reproduced the failure
on all four archived HTTPX patches. The second delivered a real interrupt to
two running jobs with a third waiting and yielded repeatedly during cleanup.
The archived cancellation implementation finished zero of two cleanups.

An isolated HTTP replay returned six 429 responses followed by success.
The merged Linux CLI stopped after request six. The updated coding profile
recovered on request seven and stopped with an error when all seven requests
were rate limited. This isolates retry behavior from the quality of the
generated changes. In a second replay, the model requested one file write
before the 429s. All retries retained the same conversation and tool result.
The write ran exactly once on both the recovery and exhaustion paths.

| Follow-up | Change tested | Checks passed | Output tokens | Meter USD |
| --- | --- | --- | ---: | ---: |
| HTTPX `xGtvwSr` | Check cleanup after partial failure across backends | 108/108 new, 1,404/1,404 existing | 92,547 | 0.3338 |
| Cancellation `UmBwfvK` | Also verify cleanup that awaits | 6/6 | 49,461 | 0.1200 |
| TOML `aReL7KZ` | Add the unattended rate-limit attempt | 60/60 new, 964/964 existing | 140,065 | 0.4775 |
| Cancellation `7AdNzhg` | Focus on the project's configured backends | 6/6 | 24,286 | 0.0457 |
| HTTPX `CYNAs9r` | Same narrower guidance | 107/108 new, 1,404/1,404 existing | 41,101 | 0.1119 |
| HTTPX `VVaZm7G` | Flag nested async iterators on edit | 106/108 new, 1,404/1,404 existing | 63,755 | 0.1679 |
| HTTPX `eD7ap2B` | Also check parser behavior against a reference | 108/108 new, 1,404/1,404 existing | 63,870 | 0.1841 |

Both cancellation reruns also finished both cleanups in the independent
interrupt check. Only the first installed an optional event loop. The TOML
rerun saw no 429s. The first HTTPX patch passed the independent check on
both backends. The second passed on asyncio but leaked nested iterators on
Trio. Its own tests covered success in both modes but only exercised a
mid-stream decoding failure synchronously.

We then added an advisory to the Python file tools. In an isolated CLI
replay, applying the before and after source of each failed HTTPX patch
raised the advisory in all five cases. It stayed quiet on the passing
patch. The replay used synthetic model replies and no verifier input.

The third fresh HTTPX trial received the advisory and passed the cleanup
checks. It accepted a trailing comma in arrays with both buffered and
streamed input. To check the parser independently, we made single-character
insertions and deletions around six JSON examples and compared acceptance
and decoded values with Python's `json.loads`. The 290 inputs were each
tested in memory and one byte at a time. The third patch disagreed on 10
of the 580 comparisons. The first two agreed on all 580.

The fourth fresh trial used the coding profile at `bfc46a3`. It received
the iterator advisory at step 13. At steps 64–66 it built its own comparison
with `json.loads` and accounted for a leading byte-order mark when decoding.
The resulting patch passed both independent cleanup checks and all 580
comparisons in addition to the Harbor verifier. The external checks were
withheld from all seven fresh runs. Their combined metered estimate was
$1.44. Two of four fresh HTTPX attempts passed across different versions.
There is only one observation on the latest version.

### Repairing saved work

For each failed HTTPX patch, a separate agent run started from the original
HTTPX base with that patch applied. This time we supplied both independent
checks, asked the agent to fix the implementation, and ran the unchanged
Harbor verifier in a separate container. We also applied the resulting patch
to another clean checkout and reran both diagnostics. The repairs measure
recovery with a reproducer. They are excluded from the benchmark.

| Saved patch | Repair | Implementation change |
| --- | --- | --- |
| `b2EcQCt` | `BLoHQvZ` | Close the response and unwind the iterators when decoding fails, including synchronous streams. |
| `ZXY2Tyr` | `GRSZabf` | Close the raw iterator and the parser's iterator when the outer generator exits. |
| `iQweasU` | `3FWjb9C` | Close the chunk and raw iterators in their respective owners, using a helper for iterators that support `aclose`. |
| `XERtNCQ` | `FDQju86` | Unwind both byte and raw iterators before closing the response, including early exits. |
| `CYNAs9r` | `W2gEGnP` | Keep both iterator handles and explicitly close them during unwinding. |
| `VVaZm7G` | `iBkmR9W` | Accept a closing bracket before the first element and reject it immediately after a comma. |

The first four rows cover the original HTTPX failures. The last two cover
the new failures found during development. **All six repairs passed** 108
new and 1,404 existing checks each, both independent cleanup tests and all
580 JSON comparisons. Only implementation files changed relative to the
saved patches.

The six repair jobs cost an estimated $0.36.
The host meter and CLI agreed on prompt, cached and output tokens for all
13 follow-ups. All 922 metered model requests returned HTTP 200, so the
rate-limit evidence comes from the controlled replay.

## Before any submission

1. Repeat both repository tasks on the exact proposed release. Add unseen
   work across both suites and the other community model settings. Review
   correctness, cost and interruption rates separately.
2. Compare the verification guidance with the previous prompt in a matched
   run. Measure whether extra checks catch errors on unrelated work and
   whether the agent stops once it has enough evidence.
3. Test the exact stable Linux GNU asset with the board's current schema,
   installation and wire checks. The local fixture exercised validation,
   digest verification, unpacking, flags, streaming and ATIF in isolation.
   It substituted a local development archive for the download. The CLI
   still reports 0.0.16 and the published binary lacks these options.
4. Keep release, upload, official evaluation and submission on hold until
   explicitly approved. No leaderboard position follows from this pilot.

## How to read the comparison

This diagnostic covers **six tasks on one model setting**. It cannot establish a
rank or predict promotion. The [community light list](https://huggingface.co/spaces/harness-hub/harness-leaderboard/blob/62314e1806886cf53a2277c5b976911b95e71eef/hlb/data/community_light.json)
dated 2026-12-18b contains 87 Terminal-Bench tasks, 50 DeepSWE tasks and three
model settings. These six were chosen for local feasibility and a mix of
terminal work and repository changes. They were used during development.
Use a fresh holdout for decisions about release quality.

- Local trials used Harbor 0.31.0, Docker on an ARM Mac, Linux x86_64 task
  images, a static musl CLI build, fresh state and the tasks' own verifiers.
  The agent received the original task on stdin. No reference solutions,
  extra verification commands, imported memories or task-specific instructions
  were supplied. For DeepSWE the agent had loopback access to the meter via
  a local stdio relay. The grader evaluated the committed patch separately.
- Task sources were [Terminal-Bench 2.1](https://github.com/harbor-framework/terminal-bench-2-1/tree/d49e28f1e4ddd13d289e85a5f312a66750951932/tasks)
  and [DeepSWE](https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks).
  The two initial DeepSWE setups failed before inference because the Docker
  sidecar needed the host architecture. Both were rerun. The ungraded rows
  remain visible in the CSV.
- The local endpoint was Oxen.ai, model `deepseek-v4-1-flash`, low effort,
  1,048,576 context tokens and 262,144 tokens of reply room. Provider routing,
  throughput, machine architecture and concurrent requests differ from the
  board. Rate limiting affected the larger jobs. Wall times are unsuitable
  for comparing harnesses here.
- Public rows came from the [trajectory archive](https://huggingface.co/spaces/harness-hub/traj-analyser)
  on December 23 alongside [leaderboard](https://huggingface.co/spaces/harness-hub/harness-leaderboard)
  version 0.1.22. In `attempts`, select the same six tasks, stage `full`,
  model `deepseek-ai/DeepSeek-V4.1-Flash`, effort `low`. Use Goose 1.63.0,
  Oppi 1.2.0+oppi.69332e8, Claude Code 2.1.300 and Codex 0.162.1. Codex has
  overlapping historical runs. Use its latest complete run on this slice,
  `20261128-113022-deepseek-v4-1-flash-full-low-7730`. Trial IDs in the CSV
  identify the exact rows. Unscored infrastructure records have blank rewards.
- Count each valid binary verifier result, including graded failures. Average
  attempts within a task, tasks within a suite, then the two suites equally,
  following the board's [per-setup weighting](https://huggingface.co/spaces/harness-hub/harness-leaderboard/blob/62314e1806886cf53a2277c5b976911b95e71eef/hlb/community_eval.py).
  Ratios of raw pass counts give different weights. Blank scores mean the
  configuration lacks coverage. Never fill the gap with a different run.
- Reprice all trials at one [reference rate](https://huggingface.co/spaces/harness-hub/harness-leaderboard/blob/62314e1806886cf53a2277c5b976911b95e71eef/hlb/data/models.json)
  to compare consumption. Each million tokens costs $0.13 for uncached input,
  $0.002 for cached input and $0.59 for output. Prompt totals include caches.
  Apply the same task and suite weighting to reference cost and output.
  Actual Oxen.ai spend estimates use $0.39, $0.0091 and $1.56 respectively,
  from reported usage. They exclude local compute and any future official run.

## Reproduce the arithmetic

The [original CSV](../benchmarks/harbor/pilot.csv) and
[repeat CSV](../benchmarks/harbor/repeat.csv) contain only trial identifiers,
task names, rewards and token counts. The [local runner](../benchmarks/harbor/README.md)
describes the sandbox and meter prerequisites for a fresh trial.

```sh
python3 benchmarks/harbor/report.py benchmarks/harbor/{pilot,repeat}.csv
python3 benchmarks/harbor/report.py benchmarks/harbor/{pilot,repeat}.csv --suite terminal-bench-2.1
python3 benchmarks/harbor/report.py benchmarks/harbor/{pilot,repeat}.csv --suite deep-swe
```
