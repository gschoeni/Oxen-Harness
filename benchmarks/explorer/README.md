# Oxen Bench

Explore the [six-task pilot](../../plans/harbor-pilot-2026-12-23.md) beside a
snapshot of the [Harness Leaderboard](https://huggingface.co/spaces/harness-hub/harness-leaderboard).
From this directory, use Node 22.12+ and npm.

```sh
npm ci
npm run dev -- --port 5178
```

Open [Oxen Bench](http://127.0.0.1:5178/). All charts and local traces run
offline. Only explicit links to public tasks, traces or sources need a
network connection. The app has no credentials, telemetry or submission path.

- **Overview** compares consecutive Oxen runs. Pick a run and suite, change
  the horizontal axis or select a point to see that harness's attempts.
  Select a bar to inspect the underlying trials. The task breakdown highlights
  the largest absolute shortfall for the selected metric and comparison.
- **Tasks** shows six pilot briefs, the 137-task community light set or the
  full 195-task catalog. Original specifications open at pinned GitHub revisions.
- **Traces** searches 66 recorded Oxen trials from five builds. The timeline
  follows tool calls in order. Orange marks nonzero exits, errors or missing
  results. A nonzero exit can be intentional. The public archive links to 437
  scored runs in the [trajectory analyser](https://huggingface.co/spaces/harness-hub/traj-analyser).
- **Leaderboard** keeps the matched pilot separate from the published board.
  Export downloads the current board and suite as CSV. Columns contain ranks,
  names, fractional pass rates, dollars per trial and counts of graded trials.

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

For automatic loading in local development or preview, set
`OXEN_BENCH_JOBS=/absolute/private/path/to/jobs` in an ignored `.env.local`
here and restart the server. The folder must contain
`<job>/<trial>/agent/trajectory.json`. Keep it outside the checkout. The
loopback server reads only the requested pilot recording, on demand. The
production build never copies the jobs folder. Public archive entries still
link to the external analyser.

## Interpretation

Both views use DeepSeek V4.1 Flash at low effort. **Latest run** shows
[18 fresh trials](../harbor/repeat.csv) with three attempts per task.
Switch to **Previous run** for the [original candidate](../harbor/pilot.csv),
which had three terminal attempts per task and one per DeepSWE task. The
change indicators compare the latest run with the previous run, and the
previous run with the original baseline. Select a change to see both values.

The matched view uses [report.py](../harbor/report.py) weighting and reference
prices. It preserves the original public peers. Only the selected Oxen run
appears in the ranking, charts and task counts. Use the task breakdown for
a direct comparison or filter Traces by build. Repair sessions and diagnostic
reruns are excluded. Each task has equal weight in its suite and each suite
has equal weight overall. The histogram counts individual trials.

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
the original captures, run `python3 snapshot.py /path/to/private-captures`
with the following files outside the checkout.

- `jobs/<job>/<trial>/result.json` and adjacent `agent/trajectory.json`
  from the local Harbor runs in the pilot CSV.
- `board.json` from the [board API](https://harness-hub-harness-leaderboard.hf.space/api/index)
  and `board/hlb/data/{benchmarks,community_light}.json` from the
  [Space revision](https://huggingface.co/spaces/harness-hub/harness-leaderboard/tree/62314e1806886cf53a2277c5b976911b95e71eef/hlb/data).
- `more.json` is an array of row objects from the trajectory analyser's
  `/api/sql` endpoint. Zip the response columns with each row. Use the six
  task slugs from the CSV in the following query.

```sql
SELECT board_harness, benchmark, task, outcome, n_calls, tok_input, tok_cached,
       tok_output, trial_run, trial, harness_version, stage, model
FROM attempts WHERE model='deepseek-ai/DeepSeek-V4.1-Flash'
  AND effort='low' AND stage='full'
  AND task IN ('httpx-streaming-json-iteration','tomlkit-toml-table-converters',
               'regex-log','multi-source-data-merger','cancel-async-tasks',
               'log-summary-date-ranges')
ORDER BY trial_run DESC LIMIT 2000
```

Live data can change. Keep the raw captures private. The extractor retains
only structured outcomes, counts, reviewed filenames and command categories.
It excludes messages, argument bodies and output text. Review the snapshot
diff before committing a refresh. Task briefs and failure notes refer to
this dated pilot.

Public results, task metadata and the unmodified logos in `public/marks`
come from [Harness Hub](https://huggingface.co/spaces/harness-hub/harness-leaderboard/tree/62314e1806886cf53a2277c5b976911b95e71eef/space/static/logos)
([Apache 2.0](public/marks/LICENSE)). Marks belong to their respective owners.
