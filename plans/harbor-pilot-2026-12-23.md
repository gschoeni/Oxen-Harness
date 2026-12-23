# Oxen Harness pilot · December 23, 2026

**Hold submission.** The candidate matched the baseline's 75% suite-weighted
score at about one third of the normalized cost. It passed all 12 terminal
attempts and one of two repository attempts. The HTTPX failure repeated
across builds. Goose averaged 79.2% with lower token costs on the same
tasks. These data support an efficiency improvement. They give little
evidence for a change in task success.

## Matched results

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

## Before any submission

1. Repeat both repository tasks on the exact proposed release. Add unseen
   work across both suites and the other community model settings. Review
   correctness, cost and interruption rates separately.
2. Investigate lifecycle checks after errors and avoid additional work after
   complete verification. Require a matched comparison before changing the
   coding prompt. The shorter prompt lost a pass in this pilot.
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

The [snapshot](../benchmarks/harbor/pilot.csv) contains only trial identifiers,
task names, rewards and token counts. The [local runner](../benchmarks/harbor/README.md)
describes the sandbox and meter prerequisites for a fresh trial.

```sh
python3 benchmarks/harbor/report.py benchmarks/harbor/pilot.csv
python3 benchmarks/harbor/report.py benchmarks/harbor/pilot.csv --suite terminal-bench-2.1
python3 benchmarks/harbor/report.py benchmarks/harbor/pilot.csv --suite deep-swe
```
