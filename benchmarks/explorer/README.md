# Oxen Bench

Use the [runbook](../README.md) to build the harness, run the pinned suite,
recover a batch or serve a static results site. Compare the latest evaluation
or the [six-task pilot](../../plans/harbor-pilot-2026-12-23.md) with a snapshot of
the [Harness Leaderboard](https://huggingface.co/spaces/harness-hub/harness-leaderboard).
From this directory, use Node 22.12+ and npm.

```sh
npm ci
npm run dev -- --port 5178
```

Open [Oxen Bench](http://127.0.0.1:5178/). All charts and local traces run
offline. Only explicit links to public tasks, traces or sources need a
network connection. The app has no credentials, telemetry or submission path.

- **[Results](http://127.0.0.1:5178/#results)** follows the latest suite batch.
  See coverage, passes, failures and ungraded trials. Filter tasks, open a
  trace, export per-task CSV or compare the 25 peers on graded tasks only.
  Select previous suite batches from **Run history**.
- **Overview** shows progress, pass rate and usage for the selected run and
  suite. Select a point to see a harness's results or a distribution bar to
  inspect trials. Task breakdown shows the six largest gaps first. Use
  **Show all** for the full list. Pick a pilot run to compare consecutive builds.
- **Tasks** shows the eligible tasks and their latest grades. Open a graded
  task for its attempts and traces. The 137-task community light set and
  195-task catalog link to original specifications at pinned GitHub revisions.
- **[Live](http://127.0.0.1:5178/#live)** lets you [watch a running trial](#watch-a-running-trial)
  from the local suite. Choose a task to follow its conversation.
- **Traces** opens on the selected evaluation. Pick **All builds** to search
  across the original 66 Oxen trials and new suite or pilot runs. The timeline
  follows tool calls in order. Orange marks nonzero exits, errors or missing
  results. A nonzero exit can be intentional. The public archive links to 450
  scored runs in the [trajectory analyser](https://huggingface.co/spaces/harness-hub/traj-analyser).
- **Leaderboard** ranks peers on the same graded tasks as Oxen. Select
  **Public board** for the published results.
  Export downloads the current board and suite as CSV. Columns contain ranks,
  names, fractional pass rates, dollars per trial and counts of graded trials.

## Automatic updates

**Latest evaluation** follows new grades on every page. Selecting an earlier
run pins it as you navigate. **Results** always shows suite batches. Without
a suite report, the dashboard opens on the latest six-task pilot.
Development and preview servers read the current files on open, on tab focus
and every 15 seconds while visible. An open detail dialog pauses refresh.

- [Run a suite](../README.md#run-the-benchmark) with `suite.py run`. Each
  batch has a stable report ID derived from its batch name. Reuse the same
  name to resume. Choose distinct IDs across machines if sharing reports.
- [Run a Harbor pilot](../harbor/README.md) or run
  `python3 benchmarks/harbor/report.py jobs/<job> ...` from the repository
  root. Group all attempts for one configuration together. The resulting
  `benchmarks/harbor/runs/harbor-*.json` contains metrics and redacted
  activity for recognized pilot tasks. Review and commit or copy that file
  for teammates. Their checkout will pick it up without the original
  jobs, a Python environment or a snapshot rebuild. For a shared folder
  set `OXEN_BENCH_DIR` to the same absolute path in the reporter and server.
- [Editing and workflow evaluations](../README.md#measure-editing-reliability)
  from this checkout save summaries in `~/.oxen-harness/bench/`. The local
  server uses the same `OXEN_HARNESS_DIR` override as the CLI. These
  evaluations have their own grading and stay in local history.
- `npm run build` packages the current portable reports as
  `dist/oxen-runs.json`. Static hosts can replace that file with one from
  a later build. Private evaluation state and raw jobs stay out of the
  build. There is no background upload or Git sync.

The pilot comparison requires all six tasks, complete grading, token counts
and the Oxen adapter's DeepSeek V4.1 Flash / low metadata. A partial
batch with matching settings adds trace summaries. Other reports,
including older jobs without effort metadata, show aggregate counts in
history. Repeated trial IDs never count twice.

## Watch a running trial

Start the development server or run `npm run build` and `npm run preview -- --port 5178`.
Run [the suite](../README.md#run-the-benchmark) on the same machine. Open
**Live** or choose **Watch live** in Results. Each running task has a
conversation. Choose one in the sidebar or the task picker on mobile.
Use **View task** to revisit the prompt or scroll up to pause following.
Choose **Jump to latest** to catch up. Each reply shows the three latest
calls with an option to reveal earlier ones. Expand a tool to inspect
its arguments and output. Output arrives with
the next model request. After grading, open the trace for the recording,
verifier and JSON. Watching is read-only and uses no extra model calls.

Previews can include private code, commands and output. Keep the server on
loopback. The suite writes a private temporary file under the jobs folder
for each running trial and removes it when the worker exits normally.
It includes up to 65,536 characters of the task and 8,192 per tool input or
result, with an 8 MiB preview limit. Copied reports, static sites and jobs
started with older runners have no live chat. For a custom jobs directory,
use the same `OXEN_BENCH_JOBS` setting as for local recordings below.

## Read a local trial

Open a trial from the **Traces** tab, a task or a chart. **Conversation** groups
tool-only steps between messages. Expand a group to inspect individual calls.
**Tool calls** searches IDs, arguments and results and can isolate edits or
nonzero exits. Choose **Step JSON** for the exact model step, including parallel
calls, or **JSON** for the complete file. **Final reply** jumps to the end.
On narrow screens the info button opens the verifier and run metrics.

The checked-in snapshot includes a task brief, recorded tool activity and
verifier results. For the actual messages and payloads, choose **Open recording**
and select that trial's `agent/trajectory.json`. The browser checks the trial
metrics and ordered tool calls. The selected file stays in memory for that
dialog. Treat raw JSON downloads and clipboard contents as private.

Local development and preview look for recordings in the ignored
`benchmarks/harbor/jobs/` and repository-root `jobs/` folders. To use an
external folder, set
`OXEN_BENCH_JOBS=/absolute/private/path/to/jobs` in an ignored `.env.local`
here and restart the server. The folder must contain
`<job>/<trial>/agent/trajectory.json`. The loopback server reads only
the requested known recording, on demand. The
production build never copies the jobs folder. Public archive entries still
link to the external analyser.

## Interpretation

Both boards use DeepSeek V4.1 Flash at low effort. The bundled latest run shows
[18 fresh trials](../harbor/repeat.csv) with three attempts per task.
The [original candidate](../harbor/pilot.csv)
had three terminal attempts per task and one per DeepSWE task. Change
indicators compare each run with its predecessor. Select a change to see both values.

The matched view uses [report.py](../harbor/report.py) weighting and reference
prices. The release includes reused trials missing from the public trace
index. Using all 450 attempts shifts the 17/18 pilot from seventh to eighth
of 26 with the same 91.7% suite mean. The historical CSV retains the original
437 public rows. Only the selected Oxen run
appears in the ranking, charts and task counts. Use the task breakdown for
a direct comparison or filter Traces by build. Repair sessions and diagnostic
reruns are excluded. Each task has equal weight in its suite and each suite
has equal weight overall.

Every verified grade counts toward the matched pass rate. The cost and
output summary uses trials with recorded usage. The leaderboard leaves
incomplete costs blank in CSV and shows a dash in the app. The Pareto frontier
compares all harnesses on the same subset of tasks with complete usage.
Its pass rates can therefore differ from the leaderboard. The distribution
counts measured trials.

Small samples, previous exposure to these tasks, versions,
cache warmth and provider differences limit comparisons. The public view
preserves full-suite scores, shared ranks and costs from the published
snapshot. Oxen has no public entry. Reference cost is distinct from actual
provider spend.

## Checks

```sh
npm test
python3 -m unittest
npx playwright install chromium
npm run test:browser  # type-check, build, serve locally and exercise the UI
```

## Oxen branding

The explorer bundles its own copy of the Oxen Hub assets so it can run
without a second checkout. The source is `oxenhub-nextjs` at `f1b44a462`.

- `public/oxen.svg` is Hub's `public/favicon.svg`. The header, browser tab and Oxen rows share this mascot.
- `src/brand.css` uses the light theme from `src/tokens`, the header gradient from `src/styles/gradientStops.ts` and the BW Seido Raw medium face from `src/styles/fonts`. Body text uses the bundled Inter variable font.

## Snapshot provenance

The checked-in snapshot is sufficient to run the app. To reproduce it from
the original captures, run the following with the inputs outside the checkout.

```sh
python3 snapshot.py /path/to/private-captures /path/to/trials.csv.gz
```

- `jobs/<job>/<trial>/result.json` and adjacent `agent/trajectory.json`
  from the local Harbor runs in the pilot CSV.
- `board.json` from the [board API](https://harness-hub-harness-leaderboard.hf.space/api/index)
  and `board/hlb/data/{benchmarks,community_light}.json` from the
  [Space revision](https://huggingface.co/spaces/harness-hub/harness-leaderboard/tree/62314e1806886cf53a2277c5b976911b95e71eef/hlb/data).
- The [official trials export](https://huggingface.co/buckets/harness-hub/harness-leaderboard/resolve/results/trials.csv.gz)
  from [the release bucket](https://huggingface.co/buckets/harness-hub/harness-leaderboard/tree/results).
  The December 23 snapshot used SHA-256
  `7a99002e8c0661c563a6cb2f9beb5c6b969b945463c2c1d7cbaab832de05f08d`.
  The extractor checks for three scored attempts per public task and peer
  and verifies pass and trial totals against the matching board capture.

Live data can change. Keep the raw captures private. The extractor retains
only structured outcomes, counts, reviewed filenames and command categories.
It excludes messages, argument bodies and output text. Review the snapshot
diff before committing a refresh. Task briefs and failure notes refer to
this dated pilot.

Public results, task metadata and the unmodified logos in `public/marks`
come from [Harness Hub](https://huggingface.co/spaces/harness-hub/harness-leaderboard/tree/62314e1806886cf53a2277c5b976911b95e71eef/space/static/logos)
([Apache 2.0](public/marks/LICENSE)). Marks belong to their respective owners.
