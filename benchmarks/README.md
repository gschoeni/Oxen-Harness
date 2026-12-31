# Run Oxen Bench locally

[View results](#view-results) · [Build the harness](#build-the-harness) · [Run the benchmark](#run-the-benchmark) · [Resume or rebuild a report](#resume-or-rebuild-a-report) · [Build a results site](#build-a-results-site)

Start at the repository root. The dashboard needs only Node and npm.
Terminal-Bench and DeepSWE also require Rust, Python, Docker, internet
access and Oxen.ai credits. Nothing here submits a score.

With just the Oxen CLI, you can [run editing and workflow evaluations](#measure-editing-reliability)
or [compare benchmarks with real usage](#review-real-usage-alongside-benchmarks).
Before tuning the harness, [plan how to validate the change](#validate-a-harness-change).

## View results

Use Node 22.12+ in a separate terminal. Keep this terminal open while running
the benchmark.

```sh
cd benchmarks/explorer
npm ci
npm run dev -- --port 5178 --strictPort
```

Open [Overview](http://127.0.0.1:5178/#overview) for progress and charts or
[Results](http://127.0.0.1:5178/#results) for individual grades. All pages
follow the latest evaluation. Use **Run history** to inspect an earlier batch.
A checkout with no suite reports opens on the six-task pilot
with a public leaderboard snapshot. To see another machine's batch, copy its
reviewed `benchmarks/harbor/runs/harbor-*.json` into the same directory.
The server checks for changes every 15 seconds while the page is visible
and no dialog is open.

- **[Live](http://127.0.0.1:5178/#live)** streams the [local suite's conversations](explorer/README.md#watch-a-running-trial).
  Pick a running task to follow its replies and expand tool calls.
- **Task results** shows the grade and attempt count. Filter by status or
  suite. Open a graded task to inspect the conversation, tool calls, verifier
  and JSON. Full messages require the local recording. **Export** downloads
  a CSV for the selected suite, including interruption counts.
- **Compare harnesses** recomputes every peer on tasks with an Oxen grade.
  Peers have three attempts per task. During a run, Oxen may have fewer.
  The comparison is provisional and local.
- **Leaderboard** separates the matched tasks from the published board.
  The [explorer guide](explorer/README.md) explains sources and privacy.

## Build the harness

Use the repository's Rust toolchain and [development prerequisites](../README.md).
For the native CLI on your computer, run the following from the repository root.

```sh
cargo build --locked -p harness-cli
./target/debug/oxen-harness --version
./target/debug/oxen-harness eval
```

`eval` lists the built-in editing tasks offline. They have a different grader
from Harbor. To try an interactive coding session after configuring your
Oxen.ai account, run `./target/debug/oxen-harness`. For one focused coding
turn, use `./target/debug/oxen-harness --coding -p "Explain the main entry point"`.
Model calls use credits.

When the shell is enabled, `--coding` can ask the model once to check a
successful file edit before finishing. It does this if there was no shell
attempt after the edit or the latest recognized test run failed. The
reminder can cost an extra round. It never executes a command by itself.
Use `--verify` to select a required check instead.

Harbor needs a **Linux x86-64** executable. Use the local source, since a
released executable can have the same version but lack the benchmark flags.
The following cross-build was tested on Apple silicon with Docker Desktop,
amd64 emulation, Rust via rustup and [uv](https://docs.astral.sh/uv/).
Run the remaining benchmark commands in the same shell.

```sh
umask 077
export BENCH_HOME="$HOME/.cache/oxen-bench"
mkdir -p "$BENCH_HOME"
uv venv --python 3.12 "$BENCH_HOME/venv"
source "$BENCH_HOME/venv/bin/activate"
uv pip install harbor==0.31.0 cargo-zigbuild==0.25.1 ziglang==0.14.1
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_DIR="$BENCH_HOME/build" CARGO_PROFILE_DEV_DEBUG=0 \
  CARGO_PROFILE_DEV_INCREMENTAL=false cargo zigbuild --locked \
  --target x86_64-unknown-linux-musl -p harness-cli
export OXEN_HARBOR_BINARY="$BENCH_HOME/build/x86_64-unknown-linux-musl/debug/oxen-harness"
file "$OXEN_HARBOR_BINARY"
shasum -a 256 "$OXEN_HARBOR_BINARY"
docker info >/dev/null
docker compose version
python -m unittest discover -s benchmarks/harbor
```

Check for a statically linked ELF x86-64 binary. Keep that file unchanged for
the lifetime of the batch. Save its digest and `git rev-parse HEAD` with
your experiment notes. Avoid starting two builds in the same directory.

## Run the benchmark

Use disposable Docker containers. The adapter runs unattended commands with
`--coding --yolo` inside the task. Never mount your home, checkout, Docker
socket or credentials in the guest. Docker Desktop must allow connected
guests to reach host loopback via `host.docker.internal`. Native Linux bridge
networking may require different host routing. Keep the meter on loopback.
DeepSWE retains its offline network settings and uses a Docker stdio relay
for the model stream only.

### 1. Prepare the pinned inputs

```sh
python benchmarks/harbor/suite.py prepare --tasks "$BENCH_HOME/tasks"
```

This downloads the eligible task files from GitHub, verifies Git blob IDs
and skips solutions. It uses no model credits. A mismatch requires a clean
task directory. The [runner](harbor/suite.py) pins
[Terminal-Bench 2.1](https://github.com/harbor-framework/terminal-bench-2-1/tree/d49e28f1e4ddd13d289e85a5f312a66750951932/tasks)
and [DeepSWE](https://github.com/datacurve-ai/deep-swe/tree/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea/tasks).

| Suite | Catalog | Eligible | Three attempts |
| --- | ---: | ---: | ---: |
| Terminal-Bench 2.1 | 87 | 77 | 231 |
| DeepSWE | 108 | 108 | 324 |
| Total | 195 | 185 | 555 |

The ten excluded tasks concern cryptanalysis, credential recovery, security
bypass or biological design. They are listed in `EXCLUDED` and appear in
coverage. They receive no grade. This scope cannot produce an official
195-task score.

### 2. Set the budget and launch

Load `OXEN_API_KEY` into the host shell from your secret manager. For example,
in zsh use `read -rs 'OXEN_API_KEY?Oxen.ai key: '` and then `export OXEN_API_KEY`.
Keep the key out of command arguments, source files, logs and the web app.
The host meter supplies a temporary credential to the adapter.

The next command **uses credits**. Set the batch budget according to your
remaining allowance. This example allows up to $135 in estimated spend for
this batch. A new batch ID starts an independent ledger. Choose a unique ID
of up to 32 lowercase letters, digits or hyphens.

```sh
export BATCH="local-$(date +%Y%m%d-%H%M%S)"
export BUDGET_USD=135
echo "$BATCH"
python benchmarks/harbor/suite.py run --tasks "$BENCH_HOME/tasks" \
  --batch "$BATCH" --attempts 3 --workers 4 --model-concurrency 3 --clean-images \
  --budget-usd "$BUDGET_USD"
```

One pass is scheduled across both suites before the next pass. For a smaller
run use `--attempts 1`. Each worker owns one task environment. In the example,
four tasks can run at once and up to three can stream model replies. The
fourth can start a container, execute tools or run checks while the others
use the model. All workers share the same budget. Attempts of the same
task run one at a time, including cleanup after a resumed run.
The runner refills each worker as it finishes. If the next task needs too
much disk, the runner can start a smaller task from the same pass. With
four workers it checks up to four positions starting at the blocked task.
Those positions stay fixed until that task starts, so a long stream of
small jobs cannot keep pushing it back.

Start with two workers on a small machine. Try `--workers 6 --model-concurrency 3`
if Docker has room and verifiers often leave model capacity idle. Reduce
workers for memory pressure or slow local tests. Reduce model concurrency
for provider overload. Waiting for model capacity or a shared cooldown uses
no credits but counts against the task deadline. Both waits share a 15-second
queue limit. If a cooldown won't fit, the client receives HTTP 429 with the
remaining delay. Each concurrency limit accepts 1–8.
The defaults are two workers and three model requests.

Allow many hours for three passes, keep the machine awake and watch free
space on both the host and Docker volume. Before each launch the runner
requires 16 GiB free on the jobs filesystem plus the declared storage of
the new and running tasks. Two 10 GiB and two 20 GiB tasks would require
76 GiB free together. Four 20 GiB tasks require 96 GiB free.
This conservative check can reduce concurrency. It
cannot enforce a Docker quota or predict unrelated writes. When space is
tight the runner keeps collecting results and rechecks after cleanup. If
the next task still cannot fit with no workers active, free space before
resuming. `--clean-images` requests removal of
task images absent before their job. Omit it to keep the images for reuse.

Each job runs one Harbor trial with no Harbor retries. The CLI uses
DeepSeek V4.1 Flash at low effort, a 1,048,576-token context and a
262,144-token maximum reply. The CLI's normal request retries still apply.
The adapter passes the task's agent timeout to builds that support
`--time-budget-secs`. This prompts the model to save and verify its work
when half and one fifth of the time remain. Harbor enforces the deadline.
A batch pinned to an earlier binary keeps its original instructions.
The meter shares numeric `Retry-After` delays across workers. Gateway
errors without a delay start a short backoff. Waiting creates no new
reservation. If the provider asks for more than 120 seconds, the runner
stops launching jobs. Wait out the delay before resuming.

The runner and `suite.py report` show how much counts against the cap.
**Estimated usage** comes from reported tokens. **Unpriced** includes
a $1 hold for each ambiguous gateway failure or missing usage record.
**Unsettled** includes $1 for each open request, including reservations
left behind by a crash. The cap includes all three. Check provider billing
for actual charges and review [meter.py](harbor/meter.py) before a new
experiment if rates have changed.

New private ledger settlements include `queue_ms` for admission and
`forward_ms` for the subsequent request through settlement, including
stream delivery. A local rejection before reservation has no ledger row.
Compare per-job totals with Harbor's agent execution time. The difference
also includes relay overhead, tool runs and client backoff. Historical
rows without timings cannot establish which phase was slow.

With `--trajectory`, current builds checkpoint complete steps to the private
ATIF file every five seconds. A tool batch appears once all its results
arrive. On a timeout the adapter tries for up to five seconds to download
and validate the checkpoint. The timeout still counts. A missing, empty or
incomplete file can leave the trial without a trace. Checkpoints omit final
token totals and can contain private prompts, arguments and tool output.

## Resume or rebuild a report

After an interruption, activate the same virtual environment, restore the
same binary, key, paths, budget and batch ID, then repeat the **run command
only**. Existing job directories are skipped, including failed grades.
The runner checks the binary SHA-256, source revisions, model, task list and
attempt count on resume. Keep the private `<batch>.config.json` with the ledger.
New batches also pin process-local Git identity defaults for guests with
missing author or committer settings. Older batches retain their original behavior.
New launches stop if Harbor fails, if a job records neither agent execution
nor a verifier result, or if the provider rejects credentials or credit. Four consecutive gateway
failures pause new launches while active workers can recover. Check container
DNS, registry access and the meter's gateway `origin` before resuming. Older
records cannot distinguish upstream HTTP errors from local transport failures.
A second controller cannot hold the same batch lock. Never reset the
ledger to resume. Only one controller should write a given report.

| Location | Contents |
| --- | --- |
| `benchmarks/harbor/jobs/<batch>.jsonl` | Private reservations and adjustments. Sum `charge` for the running estimate including open reservations. |
| `benchmarks/harbor/jobs/<batch>a<N>_<task>/` | Private Harbor results, verifier logs and recordings. Adjacent `.log` files contain launch diagnostics. |
| `benchmarks/harbor/runs/harbor-*.json` | One redacted report per batch, replaced atomically for the app. |

An unfinished directory may still show as in progress after a crash. With
the runner stopped, inspect both levels of `result.json` and the log. If a
trial never started, move only that incomplete directory outside the jobs
folder before resuming. Preserve its logs, any charges and every valid zero.
Record infrastructure gaps separately. Do not discard failures for a better
score. To regenerate the page data from existing jobs without inference,
run this with the original ID and attempt count.

```sh
python benchmarks/harbor/suite.py report --batch "$BATCH" --attempts 3
```

Valid verifier grades count even if an interruption prevented recording
usage. In that case Results shows coverage for the measured averages, leaves
incomplete totals blank and omits the comparison cost. The spend limit still
uses the host ledger. A missing verdict stays ungraded.

For external storage, set `OXEN_BENCH_JOBS` (private jobs and ledger) and/or
`OXEN_BENCH_DIR` (redacted reports) to absolute directories in both shells
before starting the benchmark and web server. The app can also read these
settings from its ignored `.env.local`. Never share raw jobs or the ledger.

## Build a results site

From the repository root in a separate terminal with Node 22.12+ installed,
run the following. The example uses a second port so the live view can stay open.

```sh
cd benchmarks/explorer
npm ci
npm run build
python3 -m http.server 5179 --bind 127.0.0.1 --directory dist
```

Open the [static Results page](http://127.0.0.1:5179/#results). Serve the
whole `dist/` directory over HTTP. The build includes the snapshot and
`dist/oxen-runs.json` as of build time. Rebuild for a newer static copy.
For live updates and local recordings from the production bundle use
`npm run preview -- --port 5179 --strictPort` in place of the Python server.
Review redacted data before sharing a build. No raw jobs, private CLI evals
or API keys belong in the site.

### Check the results

```sh
# From benchmarks/explorer
python3 -m unittest
npm test
npx playwright install chromium
npm run test:browser
```

Each graded task counts equally within its suite. Each represented suite
counts equally overall. Ungraded attempts are separate. A failed verifier
with a valid zero still counts even when a model request was interrupted.
Reference cost reprices usage at $0.13 per million uncached input tokens,
$0.002 per million cached tokens and $0.59 per million output tokens.
The page uses these rates for all comparisons. The budget meter estimates
provider spend at $0.39, $0.0091 and $1.56 respectively.

## Measure editing reliability

Run `oxen-harness eval` to list 30 built-in tasks offline. Start with one
task before running the full set. **Hosted runs use credits.** With the
default three attempts, `--run all` starts 90 independent trials.
Completed runs save an aggregate to `~/.oxen-harness/bench/` (or
`$OXEN_HARNESS_DIR/bench/`), including runs with failed grades. Keep
the JSONL output for per-attempt analysis.

```sh
oxen-harness eval --run inclusive-bound --attempts 3
oxen-harness --model MODEL eval --run all --effort medium > results.jsonl
oxen-harness --model MODEL eval --suite workflows --run all --attempts 2 > workflows.jsonl
oxen-harness --model MODEL eval --draft-model CHEAPER_MODEL --run all > routed.jsonl
```

The separate `workflows` suite adds four projects covering symbol lookup,
an API rename with decoys, a test failure report and widely separated
configuration changes. Run `oxen-harness eval --suite workflows` to browse.

Every attempt starts with a fresh temporary directory, in-memory history
and six file tools. There is no shell, no user extension and no execution
of generated code. The grader checks exact file contents, including
whitespace, line endings, missing files and unintended edits. This measures
precise editing on small fixtures. Equivalent rewrites can fail the check.

Keep the model, effort and attempt count fixed when comparing revisions.
The JSON Lines output records the run settings, each attempt and a summary.
Compare tasks solved first try (`first_passes`), at least once (`any_passes`)
and every try (`all_passes`). Inspect time, tokens, tool sequence, errors,
repeated reads, compactions and stop reason per attempt. Attempts have a
12-round limit per turn, a shared 60,000-token budget and a 180-second
timeout. With `--draft-model`, a normally completed draft that fails
grading gets a single repair turn on the primary model. The agent gets
only the verdict. Both turns count toward cost, rounds and elapsed time.
See `escalated` per trial and `escalations` in the summary. A timeout
counts as a failure. A failed check makes the command exit nonzero after
writing the summary.

`passed` counts attempts that leave the correct files. `completed_passes`
counts those that also finish normally. On a failed grade, `mismatch`
distinguishes a missing or extra file, an unrelated edit and the first
line differing from the required contents. This diagnostic stays out of
the model request. Check `stops` for repeated tool
loops, budget limits and timeouts. The summary also totals elapsed time,
prompt and completion tokens, cache reads and writes, repeated file reads
and tool errors across all attempts.

Estimated cost per passing attempt uses cached Oxen Hub rates and includes
summary calls and failed attempts. The estimate is `null` for local and
custom endpoints, missing model or tier rates, incomplete usage after a
timeout or zero passes. The first row shows the selected model's rate.

## Review real usage alongside benchmarks

`trace analyze` reads the local request log and native conversations in
SQLite for a rolling window (10 days by default). Redirect the JSON to save
a snapshot. Use `--session ID` for one conversation. No model is needed.

```sh
oxen-harness trace analyze --days 7
oxen-harness trace analyze --baseline before.jsonl --benchmark after.jsonl
oxen-harness --model MODEL trace analyze --days 10 --benchmark after.jsonl --review
```

Provide complete `eval` output including the summary, even for failing
runs. A pair needs the same primary model, reasoning effort, suite, task IDs
and attempt numbers. The draft policy may differ. Watch completed passes,
regressions and cost per completed pass alongside total cost. Each trial
is a fresh sample, so repeat comparisons before changing defaults.

`--review` makes a tool-free call for up to three experiments, or a diagnostic
when evidence is thin. **Hosted reviews use credits.** The model receives
aggregate counts, timings, token totals and cost estimates with fixed categories. Prompts,
paths, commands, outputs, session IDs, unknown tool names, task IDs and
benchmark free text stay local. No suggestions are applied automatically.

Request groups count each call once, with idle gaps of at least five minutes
taking precedence. Input without a cache hit includes cache writes.
`warm_misses` counts append-only requests with over 20,000 input tokens
and less than 20% cached after a gap under five minutes. It excludes retries,
tool changes and changes of model, tier or effort. `between_hits` counts
those surrounded by two requests with at least 80% cached. These are
diagnostic leads. Stable input cannot guarantee a provider cache hit.
`malformed_lines` counts unparseable lines in the scanned log, including
those that cannot be dated. Missing sources appear as `null`. Tool result
sizes count stored JSON bytes. Overlap measures requested lines for reads
with explicit limits up to 2,000 between potential mutations in one turn.
A shell exit can be an expected probe. Edit error categories use known
diagnostic wording. Treat both as leads to reproduce.

## Validate a harness change

The [first full evaluation review](harbor/failure-review.md) lists every
failed grade, ungraded job, comparison attempt and diagnostic check.

Follow the [project rules](../AGENTS.md#learning-from-benchmarks-and-traces).
Use the following questions in the change summary. Keep private recordings
local and use synthetic examples for regression tests.

| Question | Evidence to record |
| --- | --- |
| What broke for a user? | The expected behavior, the first divergence and a plausible alternative explanation. Identify the build. Keep benchmark and real usage observations separate. |
| What distinguishes the causes? | A minimal reproduction, a similar success and the result that would rule out the proposed cause. If the evidence is ambiguous, gather that evidence first. |
| Where does the fix belong? | The component that owns the behavior and the ordinary runtime signal it can use. Explain why a narrower fix would fail before adding global guidance, retries or budget. |
| Where else should it work? | A different workflow that exercises the same mechanism and a nearby case that should behave exactly as before. Check both builds. |
| What changed in independent use? | The held-out sample, completed passes, new failures, cost per completed pass, latency and remaining uncertainty. Mark unmeasured effects explicitly. |

**Example.** In the [failure review](harbor/README.md#failure-review-at-74-grades),
some test commands printed failures and returned zero. A pipeline can report
the final filter's success even when the test runner failed. Run a failing
producer directly and through a successful filter, then check each exit
status. If the producer also returned zero, investigate the runner before
changing shell behavior. A matching word in the output proves very little.

Test the same mechanism with a build command piped through a log formatter.
Use a successful run reporting `0 failed` as a negative control. The agent
should verify the producer's status before claiming success. Preserve the
shell's actual result. Hard-coding a particular test suite's error text
would miss the build failure and could flag the successful run.

For a cost optimization, apply the same test. Before suppressing repeated
reads, check whether the agent already has the requested content. A read
after an edit or context eviction may be essential. Measure cost per
completed pass across unrelated workflows, including the cost of any new
instructions and recovery calls.

**Before comparing builds**, choose the success metric and acceptable
trade-offs. Reserve unrelated tasks or fresh sessions before tuning.
Keep variants of the same task or session together. Once a result guides
a change, move that case into the development set. If the whole suite has
already informed the fix, label reruns as development evidence and use a
fresh workload to assess transfer.

Run a separate batch with the same model, effort, limits, verifier, task
mix and attempt count except for the variable under test. Keep all attempts
and report missing grades and usage. Repeat noisy comparisons. A deterministic
regression test can establish a bug fix even when the effect on overall
quality, cost or speed remains unknown.
