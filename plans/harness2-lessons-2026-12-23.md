# What to try from Harness²

Use [Harness²](https://github.com/google-research/harness2) as an offline
experiment design for Oxen. Keep the normal coding turn fast. Even a
single improvement step involves a reference run, a general candidate,
a domain candidate and a run of the combined changes. The editor and
selection work add further cost. See the [paper, sections 2 and 4](https://arxiv.org/html/2610.14224v1)
and [experiment guide](https://github.com/google-research/harness2/blob/main/docs/EXPERIMENTS.md).

## Which parts earned their keep?

With Gemini 3.5 Flash and OpenCode, directly revising the harness without
reference runs, candidate trials or prior lessons dropped WorkBuddy Code
from 73.4 to 63.2. At one improvement step, replacing the two specialist
roles with generic proposals lost 2.9 points on WorkBuddy and 3.7 on
JobBench. Removing the library lost 3.1 and 1.8 points respectively.
See [Table 3 and Figure 7](https://arxiv.org/html/2610.14224v1#S4).

In a separate five-way parallel experiment, removing skills, scripts or
the prompt group from the improved harness cost 5.3, 3.7 and 1.5 points
respectively on the WorkBuddy average. These are separate ablations of
one configuration. They cannot predict gains on Oxen or be added together.
See [Appendix E.1, Table 6](https://arxiv.org/pdf/2610.14224).

Our [coding profile](../README.md) already supports shell checks with a
small tool set. Try a narrowly triggered verification step before increasing
the system prompt on every request. Keep a reviewed record of the trigger,
the observed failure, a reproducer, measured cost and regressions. Start
each experiment from a known build and retrieve relevant lessons on demand.
Keep benchmark notes separate from personal and project memories.

## Two concrete experiments

1. **Test state across interfaces.** In the [December pilot](harbor-pilot-2026-12-23.md#fresh-run-after-the-fixes),
   HTTPX trial `Y5pJMrZ` passed both cleanup probes and 580 parser comparisons.
   A byte or text reader could still replay a consumed response. The general
   candidate should identify state shared across public entry points.
   The scoped candidate should test a second, different reader after the
   first consumes a resource. Try this on unseen stream and iterator
   implementations. Keep task names and hidden verifier details out of prompts.
2. **Measure the cost of edit and verification rounds.** TOML contributed
   97% of the increase in weighted cost, with just one earlier sample.
   The three fresh trials had 22, 14 and 10 shell calls labeled `pytest`
   by the [trace extractor](../benchmarks/explorer/snapshot.py). Comparing
   exact commands within each trial found zero repeats after a successful
   identical command between typed edits. This check resets at each
   `edit_file` or `write_file`. It cannot tell if different commands test
   the same behavior or a shell command changes state. Compare batching
   related edits and using focused checks between batches, retaining final
   regression coverage. Count verification rounds and tokens per success.

## Expand coverage without mixing scores

| Source | Useful test for Oxen | What to record |
| --- | --- | --- |
| [WorkBuddy-Bench](https://github.com/Tencent/workbuddy-bench) | A mixed-format file task with inconsistent dates or identifiers. Reopen the finished artifact and check relationships and totals. | Correct cells, preserved structure, complete artifact and cost. Google's [adapter](https://github.com/google-research/harness2/blob/main/docs/BENCHMARKS.md) currently requires Vertex Gemini. Start with an original local fixture on Oxen.ai. |
| [JobBench](https://github.com/Job-Bench/job-bench-eval) | Reconcile conflicting source files and trace each output figure to evidence. The [paper's case study](https://arxiv.org/html/2610.14224v1#S4) found missed reconciliation and missing readback. | Score each rubric block only when every required criterion passes. Report task coverage and judge errors. |
| [Harvey LAB](https://github.com/harveyai/harvey-labs) | A document review with a deliberately conflicting amendment. Separate evidence extraction and final completeness. | Preserve both fraction of criteria met and all-pass, with unavailable judgments explicitly ungraded as in the [runner guide](https://github.com/google-research/harness2/blob/main/docs/BENCHMARKS.md). |

## Decision rule

Use [aggregate local trace review](../benchmarks/README.md#review-real-usage-alongside-benchmarks)
to find recurring problems and the exposed pilot for development. Compare
the baseline, each candidate and their combination on the same fixtures.
Include unchanged-harness retries at the same total budget. Charge for
editor, execution, selection and grading calls, including failed attempts.
Track median and tail latency, cache misses, weighted success, cost per
success and regressions. Record actual provider spend separately from
reference prices.

Freeze the winning configuration before trying fresh held-out tasks.
Keep rubrics, verifier output and held-out traces away from the editor and
executor. Adopt only a reproducible improvement at comparable cost or a
saving at comparable quality. Report inconclusive samples as such. These
are proposed trials. The existing six-task result remains a development
comparison.
