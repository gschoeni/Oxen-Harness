# Local Harness Leaderboard checks

**Start with the [Oxen Bench runbook](../README.md)** to build the Linux CLI,
prepare the eligible tasks, run a metered suite with `suite.py` and view live
results. The suite runner provides its own host meter and offline relay.
The instructions below cover individual pilot jobs with a custom meter and
the historical CSV comparison.

This directory supports two independent paths. Harbor runs a local Linux build
against real task verifiers. The manifest generator stages files for a future
[Harness Leaderboard](https://huggingface.co/spaces/harness-hub/harness-leaderboard)
review. Neither path uploads results or opens a pull request.

See the [six-task pilot](../../plans/harbor-pilot-2026-12-23.md) for the
matched comparison and its limitations. The historical CSV uses 437 public
trials. The explorer uses all 450 scored public attempts on the pilot from
the official release. Recompute the historical table offline from the
repository root with
`python3 benchmarks/harbor/report.py benchmarks/harbor/{pilot,repeat}.csv`.
The `candidate` rows are the previous run. The `repeat` rows are three
new attempts per task with the same model, effort and task inputs.

## Run a pilot

Use Python 3.12, Docker and a disposable task environment. These tasks run
shell commands without interactive approval. Keep the checkout, home directory,
Docker socket and provider credentials outside the guest. Treat the entire
job directory as private. ATIF includes prompts, paths, commands and tool output.

```sh
uv venv --python 3.12 /tmp/oxen-harbor
source /tmp/oxen-harbor/bin/activate
uv pip install harbor==0.31.0
python -m unittest discover -s benchmarks/harbor
export PYTHONPATH="$PWD/benchmarks/harbor"
```

Build the CLI from this checkout on Linux x86_64 with
`cargo build --locked --release -p harness-cli`. A static musl build also
works on minimal images. On an ARM host use a matching cross-build and
amd64 emulation for x86_64 task images. Do not force the architecture of
Harbor's egress sidecar.

Set `OXEN_HARBOR_URL` to a Chat Completions meter reachable from the guest,
including its API prefix. Set `OXEN_HARBOR_KEY` to a disposable, spending-limited
credential for that meter. The meter must forward only the chosen model to
Oxen.ai, preserve streaming usage and enforce the budget outside the sandbox.
A task with no network requires a runner-provided in-guest meter on loopback.
Leave task network settings intact. The adapter does not provision the meter.
Model calls use credits.

```sh
export OXEN_HARBOR_BINARY="$PWD/target/release/oxen-harness"
export OXEN_HARBOR_CONTEXT_WINDOW=1048576
export OXEN_HARBOR_MAX_OUTPUT_TOKENS=262144
python benchmarks/harbor/run.py "$TASK_DIR"
```

Pass multiple task directories to run a batch. Use `--attempts 3` for three
samples per task. The runner uses DeepSeek V4.1 Flash at low effort, one
trial at a time, with no retries. It collects just these jobs, then writes
one [Oxen Bench](../explorer/README.md) report after grading. Private logs
go to the ignored `benchmarks/harbor/jobs/` directory. To store them outside
the checkout, export the same absolute `OXEN_BENCH_JOBS` in the runner and
app shells.

For custom Harbor options or existing jobs, use the underlying commands.

```sh
export OXEN_HARBOR_REASONING_EFFORT=low
harbor run -a oxen:Oxen -m deepseek-v4-1-flash -p "$TASK_DIR" \
  --no-force-build --max-retries 0 -n 1 --jobs-dir jobs
python benchmarks/harbor/report.py jobs/* --export trials.csv
```

`TASK_DIR` points to a task containing `task.toml`. Use a fresh jobs directory
for each configuration. The report assumes DeepSeek V4.1 Flash at low effort
and the pilot's fixed reference rates. Use `--label` to distinguish builds,
`--suite terminal-bench-2.1` or `--suite deep-swe` to inspect a single suite.
It accepts multiple CSVs and completed Harbor jobs together. A missing task
blocks the combined score. A missing token count blocks the cost comparison.
The cost covers scored attempts. Count all calls, including aborted trials,
in the meter for budgeting.

Both `run.py` and `report.py` on finished jobs save a redacted report under
`benchmarks/harbor/runs/` by default. Repeating the same group of trials
updates one file. Review and include that JSON with the experiment for
other checkouts. Nothing is uploaded. CSV-only comparisons and
`report.py --no-bench` skip this step. Use the latter for diagnostic
experiments and repair attempts. The standalone `harbor run` command
does not invoke our reporter.

## Stage a release locally

The published CLI 0.0.16 lacks the headless options. Once a newer stable
release has been verified, run the following with its actual Linux GNU asset.

```sh
python benchmarks/harbor/manifest.py "$ARCHIVE" "$STAGING_DIR"
```

This pins the archive digest and writes only `manifest.json` and `logo.png` in
a new `community/oxen-harness` directory. Check the digest against the release
checksums and confirm the public download, extracted executable and version.
Run the current board's schema, install and wire checks on the exact artifact.
Keep the package local until the pilot is satisfactory and submission is
explicitly approved. A staged folder has no standing on the leaderboard.

## December 23 suite checkpoint

The [portable report](runs/harbor-5ae78f1ecd1113bc0082.json) for `bench26`
updates in place on the running machine. In the first 12 grades Oxen
passed 6/7 Terminal-Bench and 4/5 DeepSWE trials
(82.86% with equal suite weights). Both failures count. One run stopped
after provider overload responses. This is early coverage with several
previously studied tasks. It gives no full-suite rank.

The [suite run](../README.md#run-the-benchmark) uses three attempts on each
eligible task, the same Linux x86-64 executable as the December repeat
(coding profile from `bfc46a3`), Harbor 0.31.0 and the original verifiers.
The binary SHA-256 is
`74c13a7b55a365dc085f5b063190954cb74e84c8a25059a81562fd1587539256`.
The first eight jobs used a temporary local launcher with the same settings.
Concurrency fell from four to three after rate limiting. The batch ledger
includes these early calls. Use the current report for later coverage.

### Failure review at 74 grades

The first 37 eligible attempts in each suite produced 31 Terminal-Bench
passes and 29 DeepSWE passes. These 60/74 results are provisional. In
Oxen Bench, open **Results → Failed** and select an attempt for its
reviewed verifier note. Each note belongs to one recording. Private logs
and verifier output stay on the running machine.

| Evidence | Next check |
| --- | --- |
| Five DeepSWE runs missed one new check each despite passing all existing checks. Two others missed several. | Exercise the public API from a fresh caller. Check initialization order, defaults, errors and exact serialization after the final edit. |
| Eleven piped test commands across five of those runs reported exit 0 alongside failure output. | Check the runner's exit code independently. A filter can hide that status. The conflicting signals alone do not establish why the final grade failed. |
| Four consecutive HTTP 529 responses stopped TOML conversion work. | Replay overload with the longer capacity retry window. |
| Two timeouts left no requested file. | Save a usable result early. Verify the final path and contents before the external deadline. |
| The other four misses concerned deployment, a learned graph, extracted addresses and a script requirement. | Check the final deployment from a separate client and compare artifacts against independent examples and the requested format. |

Replaying the shell check over the 463 recorded zero exits in these failed
attempts flagged all 11 conflicting results and no other commands. A
separate offline Linux run with simulated model responses verified overload
recovery, the warning, the deadline reminder and the saved recording.

The pinned binary predates these changes. A fresh matched batch is needed
to measure recovery. The original failures and all metered charges remain.

### Estimating parallel throughput

Those 74 attempts took 14.35 combined hours, including 12.14 in the agent
and 1.75 in verification. A scheduling replay used each trial's actual
start order and durations before, during and after agent execution. Each
free worker started the next task and held one of three model slots for
the entire agent phase. Estimated elapsed time was 4.89 hours with three
workers, 4.31 with four and 4.20 with six. Four workers are a reasonable
first experiment on a host with enough memory.

This replay assumes fixed durations. Real slots are released during tool
calls, and CPU contention, image pulls and provider limits can change the
result. Compare actual completed trials per hour, timeout rate and cost
on the same tasks before increasing parallelism further.
