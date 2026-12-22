# Harness evaluation, 22 December 2026

**Takeaway.** Across 120 matched pairs, cost per correct, normally completed attempt fell from $0.00560 to $0.00488 (12.9%). The same 117 attempts left correct files on each build. More of those attempts finished normally. Keep draft routing optional.

## Hosted editing trials

Oxen Hub, `editing-v1`, default effort, 30 tasks, fresh temporary workspace and in-memory history on every attempt. One run per model on each side, then two more attempts per task on DeepSeek. Matched by model, task and attempt within each run. The baseline was `a5c2573`. The first candidate included the coding prompt, symbol lookup and repeated-read changes through `73b0ef7`. The repeat also included `fa11d12` and the expanded evaluation driver with drafting off. Neither the later ambiguous-match diagnostic nor the final polish was part of the matched experiment.

| Model and build | Exact files | Exact and completed | Rounds | Prompt tokens | Output tokens | Sum of trial seconds | Estimated USD |
|---|---:|---:|---:|---:|---:|---:|---:|
| Gemini 3.8 Flash baseline | 30/30 | 29 | 204 | 400,622 | 26,917 | 602.8 | 0.4001 |
| Gemini 3.8 Flash candidate | 30/30 | 30 | 185 | 364,099 | 26,746 | 558.2 | 0.3734 |
| DeepSeek v4.1 Flash baseline | 87/90 | 82 | 563 | 1,420,398 | 98,926 | 583.8 | 0.2216 |
| DeepSeek v4.1 Flash candidate | 87/90 | 86 | 521 | 1,324,899 | 85,320 | 515.4 | 0.1924 |
| Combined baseline | 117/120 | 111 | 767 | 1,821,020 | 125,843 | 1,186.6 | 0.6217 |
| Combined candidate | 117/120 | 116 | 706 | 1,688,998 | 112,066 | 1,073.6 | 0.5658 |

Total estimated spend fell 9.0% and summed trial duration fell 9.5%. The candidate was cheaper in 73 pairs and faster in 67. It used **more** prompt tokens in 68 pairs. The largest reductions outweighed smaller increases. Tool errors totaled four on each side. The DeepSeek repeat went from two errors to three. No paired exact-file result flipped.

Prices use the cached model rates, including cache discounts and failed attempts. These are estimates. Runs overlapped, provider latency and cache hits varied, and repeated attempts share tasks. The combined measure weights DeepSeek three times as heavily as Gemini. These are small editing projects. The trials cannot establish the effect of any one feature, cold resume savings or production success rates.

## Additional checks

* `workflows-v1` on DeepSeek, two attempts on each of four tasks. All eight passed exact grading. One widely separated configuration edit reached the session budget before finishing normally.
* Draft DeepSeek with Gemini repair, 30 editing trials. 29 completed passes, $0.1044 estimated. The one escalation failed on `clamp-retries`. Gemini alone scored 30, and DeepSeek alone scored 29 at lower cost. No automatic model choice follows from this result.
* On `clamp-retries` the reference leaves the Python declaration unchanged and changes the called function. Two diagnostic reruns differed on line 1. A separate DeepSeek-to-Sonnet test failed twice. A longer prompt asking for a concrete example failed twice again and cost more, so it was discarded. The original task and grader remain unchanged.
* Scripted CLI replay on the polished build reduced a second overlapping read from 17,160 to 1,907 bytes and the three requests together from 82,049 to 66,564 bytes. A named definition returned 73 bytes vs 10,100 for a full read on the same build. Both requests together used 19,005 vs 29,994 bytes. These are payload sizes. The script forces the tool choices.
* A scripted correct writer passed all 30 editing fixtures. With one missing edit it passed two of three attempts and the CLI exited nonzero. The headless replay also covered a loop stop, unknown project, successful first check, one repaired check and a failed recheck.

## Reproduce

Keep a copy of each build. Use the same model, effort and attempt count on both. Hosted tests and `--review` consume credits. Local analysis is free of model calls.

```sh
python3 scripts/harness-replay.py --baseline /path/to/baseline
/path/to/baseline --model deepseek-v4-1-flash eval --run all --attempts 2 > before.jsonl
target/debug/oxen-harness --model deepseek-v4-1-flash eval --run all --attempts 2 > after.jsonl
target/debug/oxen-harness trace analyze --baseline before.jsonl --benchmark after.jsonl
```

Keep the summary even if grading returns exit code 1. Run `--suite workflows` separately. Use `trace analyze --review` for ranked hypotheses. Validate each against the code and a reproducible failing case. Review can propose redundant checks or infer causation from counts. Keep actual user activity out of version control.

## Large prompt cache control

An isolated, synthetic Oxen Hub run with Gemini 4 Neon kept the serialized
message prefix byte-identical across 16 requests of about 40,000 input
tokens each. The first three reported zero cached tokens. Calls 4 through 16
reported 37,660 to 37,887 cached tokens. A delayed warm-up is consistent
with this run. It cannot establish why a warm prefix sometimes loses its
hit or how much of that cost the harness can avoid. Reproduce with
`cargo test -p harness-agent --test live_cache_probe large_prefix -- --ignored --nocapture`.
This uses real credits.

## Cross-session memory

Run `cargo build --workspace` and `scripts/bench-memory.py --check` from the
repository root. To compare another build, use `scripts/bench-memory.py
/path/to/oxen-harness` without the regression thresholds. The script creates
a temporary home and SQLite database and starts a fresh CLI process for each
prompt. A local streaming server checks the context sent to the model and
replies with fixed text. All notes and prompts are synthetic.

| Measure | Before (`6fba0a3`) | Local learning (`4464e8d`) |
| --- | ---: | ---: |
| Exact topic recalled | 100/100 | 100/100 |
| Paraphrase recalled | 0/100 | 70/100 |
| Explicit save recalled in a fresh process | 0/10 | 10/10 |
| Correction recalled in a fresh process | 0/10 | 10/10 |
| Correction recalled for an install question | 0/10 | 10/10 |
| Unrelated prompts with a memory | 0/10 | 0/10 |
| Cross-project probes with a memory | 0/10 | 0/10 |
| Requests / CLI processes | 271/271 | 271/271 |
| Mean estimated tokens added by memory | 11.8 | 23.6 |
| Peak estimated tokens added by memory | 33 | 33 |
| Median CLI process time on the test machine | 20.3 ms | 21.6 ms |

The ten topic pairs repeat across ten project directories with distinct
markers. Seven paraphrase patterns matched. The remaining three involve
telemetry, caching and migrations. No new save echoed its own text as a
memory, no tested correction retrieved the old note, and no extra imported
excerpt was attached to the topic queries. The 33-token peak reflects these
short fixtures. Token estimates use four characters per token. The latency
measurement includes process startup and varies with machine load.

This measures retrieval and isolation on a small fixed vocabulary. It
cannot establish general semantic recall, answer quality, model-assisted
selection quality or live provider cost. Hosted spend for this comparison
was $0. The assisted path has separate mocked tests for consent, redaction,
model choice, call count and revision-bound replacement.
