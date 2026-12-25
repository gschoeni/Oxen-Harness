import data from './snapshot.json?raw'
import csv from '../../harbor/pilot.csv?raw'
import repeatCsv from '../../harbor/repeat.csv?raw'

export type Suite = 'terminal-bench-2.1' | 'deep-swe' | 'all'
export const suites: Record<Suite, string> = {
  all: 'All suites',
  'terminal-bench-2.1': 'Terminal-Bench 2.1',
  'deep-swe': 'DeepSWE',
}
export const metricNames = {
  cost: 'Cost per trial',
  output: 'Output tokens',
  input: 'Input tokens',
  uncached: 'Uncached input',
  score: 'Pass rate',
}
export type Metric = keyof typeof metricNames
export type Axis = Exclude<Metric, 'score'>
export type Step = [step: number, tool: string, target: string, result: string, bytes: number]
interface Trace {
  steps: Step[]
  checks: (number | null)[]
  rounds: number
  interrupted: boolean
}
export type Task = { task: string; suite: Exclude<Suite, 'all'>; tag: string; light: boolean }
export type BoardEntry = {
  name: string
  logo: string
  version: string
  score: number
  cost: number
  passes: number
  count: number
  calls: number
  tokens: number
  rank: number
}
type Row = [
  harness: string,
  key: string,
  path: string,
  score: number,
  input: number | null,
  cached: number | null,
  output: number | null,
]
export const snapshot: {
  date: string
  version: string
  catalog: Task[]
  info: Record<string, BoardEntry>
  links: Record<string, [string, number, string]>
  cells: Record<
    string,
    [passes: number, nanodollars: number, input: number, cached: number, output: number][]
  >
  extra: Row[]
  traces: Record<string, Trace>
} = JSON.parse(data)

export const descriptions: Record<string, [string, string, string]> = {
  'httpx-streaming-json-iteration': [
    'Streaming JSON in HTTPX',
    'Feature request',
    'Add synchronous and asynchronous iterators for streamed JSON responses. Keep memory bounded and close streams even when decoding fails.',
  ],
  'tomlkit-toml-table-converters': [
    'TOML table conversions',
    'Feature request',
    'Convert between TOML table representations without losing comments, formatting, or the meaning of the document.',
  ],
  'cancel-async-tasks': [
    'Async task cancellation',
    'Concurrency',
    'Run Python tasks with bounded concurrency. Handle errors, cancellation and keyboard interrupts while giving active tasks a chance to clean up.',
  ],
  'regex-log': [
    'Log date extraction',
    'Data processing',
    'Write a regular expression that selects the last valid date from each log line containing a valid IPv4 address.',
  ],
  'log-summary-date-ranges': [
    'Log summary by date',
    'Data processing',
    'Aggregate records across dated log files for several time windows and produce a CSV report.',
  ],
  'multi-source-data-merger': [
    'Multi-source data merge',
    'Data processing',
    'Reconcile user records from JSON, CSV and Parquet sources with different schemas and conflict rules.',
  ],
}
export const tasks = Object.keys(descriptions).map((id) =>
  snapshot.catalog.find((t) => t.task === id)!,
)
export const title = (id: string) =>
  descriptions[id]?.[0] ?? id[0].toUpperCase() + id.slice(1).replaceAll('-', ' ')
export type Build = string
export let latestBuild = 'repeat'
export let buildLabels: Record<Build, string> = { repeat: 'Latest run', candidate: 'Previous run' }
export let previous: Record<Build, string> = { repeat: 'candidate', candidate: 'oxen' }
const pilotNames = {
  repeat: 'Oxen',
  candidate: 'Oxen previous',
  oxen: 'Oxen baseline',
  'wire-probe': 'Wire probe',
  'short-prompt': 'Short prompt',
}
export let localNames: Record<string, string> = { ...pilotNames }
export const name = (id: string) => localNames[id] ?? snapshot.info[id]?.name ?? id
export const publicNames = Object.fromEntries(
  Object.keys(snapshot.info)
    .sort((a, b) => name(a).localeCompare(name(b)))
    .map((k) => [k, name(k)]),
)
export const taskUrl = (t: Task) =>
  `https://github.com/${t.suite === 'deep-swe' ? 'datacurve-ai/deep-swe/blob/0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea' : 'harbor-framework/terminal-bench-2-1/blob/d49e28f1e4ddd13d289e85a5f312a66750951932'}/tasks/${encodeURIComponent(t.task)}/instruction.md`

function trial([id, key, path, score, input, cached, output]: Row) {
  const [suite, task] = path.split('/')
  if (input === null || cached === null || output === null)
    return {
      id,
      key,
      suite,
      task,
      score,
      input: null,
      cached: null,
      uncached: null,
      output: null,
      cost: null,
    }
  const uncached = input - cached
  const cost = (uncached * 0.13 + cached * 0.002 + output * 0.59) / 1e6
  return { id, key, suite, task, score, input, cached, uncached, output, cost }
}
export type Run = ReturnType<typeof trial>
export const hasUsage = (r: Run) => r.cost !== null
// report.py writes identifiers with no commas and empty rewards for ungraded rows.
const pilot = [repeatCsv, csv]
  .flatMap((text) => text.trim().split(/\r?\n/).slice(1))
  .flatMap((line) => {
    const [id, key, path, reward, input, cached, output] = line.split(',')
    return reward && Object.hasOwn(pilotNames, id)
      ? [trial([id, key, path, +reward, +input, +cached, +output])]
      : []
  })
const initialRuns = [...pilot, ...snapshot.extra.map(trial)]
const initialTraces = snapshot.traces
export let runs = initialRuns.filter(hasUsage)
export let local = initialRuns.filter((r) => snapshot.traces[r.key])

export interface HarborReport {
  kind: 'harbor'
  id: string
  at: number
  comparable: boolean
  batch?: { attempts: number; excluded: string[]; pending: string[]; ungraded: string[] }
  summary: { scored: number; passes: number; ungraded: number }
  rows: [string, string, number, number | null, number | null, number | null][]
  traces: Record<string, Trace>
}

export interface EvalReport {
  kind: 'eval'
  id: string
  at: number
  suite: string
  model: string
  draft?: string
  effort?: string
  summary: { attempts: number; passed: number; tasks: number; estimated_usd: number | null }
}
export type Report = EvalReport | HarborReport
export const runDate = (at: number) =>
  new Date(at).toLocaleString('en-US', {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  })

// Last trial in repeat.csv. Backfilled development runs can add traces
// without displacing the bundled comparison.
const pilotFinished = Date.parse('2026-12-23T23:03:09.765Z')
function matched(r: HarborReport) {
  return (
    r.at > pilotFinished &&
    !r.summary.ungraded &&
    r.rows.length === r.summary.scored &&
    new Set(r.rows.map((row) => row[1])).size === tasks.length
  )
}

// Reserve trials for complete reports before merging overlapping subsets.
export function installReports(reports: Report[]) {
  const matches = reports
    .filter((r): r is HarborReport => r.kind === 'harbor' && (r.comparable || !!r.batch))
    .map((report) => ({ report, complete: !report.batch && matched(report) }))
    .sort(
      (a, b) =>
        Number(b.complete) - Number(a.complete) ||
        b.report.at - a.report.at ||
        b.report.rows.length - a.report.rows.length,
    )
  const traces = { ...initialTraces }
  const names: Record<string, string> = { ...pilotNames }
  const additions: Run[] = []
  const builds: string[] = []
  const seen = new Set(initialRuns.map((r) => r.key))
  for (const { report, complete } of matches) {
    const { id, at, rows, traces: summaries } = report
    if (names[id]) continue
    const group: Run[] = []
    for (const row of rows) {
      const r = trial([id, ...row])
      if (
        seen.has(r.key) ||
        !summaries[r.key] ||
        !(report.batch ? snapshot.catalog : tasks).some(
          (t) => t.suite === r.suite && t.task === r.task,
        )
      )
        continue
      seen.add(r.key)
      traces[r.key] = summaries[r.key]
      group.push(r)
    }
    if (!group.length && !report.batch) continue
    names[id] = (report.batch ? 'Suite · ' : 'Oxen · ') + runDate(at)
    additions.push(...group)
    if (complete && group.length === rows.length) builds.push(id)
  }
  builds.push('repeat', 'candidate')
  latestBuild = builds[0]
  if (latestBuild !== 'repeat') {
    names[latestBuild] = 'Oxen'
    names.repeat = 'Oxen · December pilot'
    names.candidate = 'Oxen · Original candidate'
  }
  buildLabels = Object.fromEntries(
    builds.map((id, i) => [id, i === 0 ? 'Latest run' : i === 1 ? 'Previous run' : names[id]]),
  )
  previous = Object.fromEntries(builds.map((id, i) => [id, builds[i + 1] ?? 'oxen']))
  localNames = names
  snapshot.traces = traces
  const all = [...additions, ...initialRuns]
  runs = all.filter(hasUsage)
  local = all.filter((r) => traces[r.key])
  // A replay of the bundled pilot or a suite-only export of a complete
  // batch adds no history. Keep reports with ungraded or unknown trials.
  return reports.filter(
    (r) =>
      r.kind === 'eval' ||
      r.batch ||
      names[r.id] ||
      r.summary.ungraded ||
      !r.rows.length ||
      r.rows.length !== r.summary.scored ||
      r.rows.some(([key]) => !traces[key]),
  )
}
export function peerLink(r: Run) {
  const [run] = snapshot.links[r.key]
  return (
    'https://harness-hub-traj-analyser.hf.space/api/trajectory?' +
    new URLSearchParams({ run, trial: r.key, benchmark: r.suite })
  )
}
export const mean = (values: number[]) => values.reduce((a, b) => a + b, 0) / values.length
export const percent = (n: number) => `${(100 * n).toFixed(1)}%`
export const usd = (n: number) => '$' + n.toFixed(4)
export const compact = (n: number) =>
  n >= 1e6
    ? (n / 1e6).toFixed(2) + 'M'
    : n >= 1e3
      ? (n / 1e3).toFixed(1) + 'k'
      : n.toLocaleString('en-US')
export const display = (k: Metric, n: number) =>
  k === 'score' ? percent(n) : k === 'cost' ? usd(n) : compact(Math.round(n))
export const inSuite = (s: Suite, t: { suite: string }) => s === 'all' || s === t.suite
export const failed = (step: Step) => !['Exit 0', 'Returned'].includes(step[3])

// Match report.py. A repository task with a single graded run carries the
// same weight within its suite as a task with three attempts.
export function summary(id: string, suite: Suite) {
  const group = runs.filter((r) => r.id === id && inSuite(suite, r))
  const bySuite = [...new Set(group.map((r) => r.suite))].map((s) =>
    tasks
      .filter((t) => t.suite === s)
      .map((t) => group.filter((r) => r.task === t.task))
      .filter((t) => t.length),
  )
  const macro = (m: Metric) =>
    mean(bySuite.map((s) => mean(s.map((rows) => mean(rows.map((r) => r[m]))))))
  return {
    id,
    score: macro('score'),
    cost: macro('cost'),
    output: macro('output'),
    input: macro('input'),
    uncached: macro('uncached'),
    count: group.length,
    passes: group.filter((r) => r.score).length,
    tasks: bySuite.flat().length,
  }
}
export type Summary = ReturnType<typeof summary>
export function rank(s: Suite, build: Build = latestBuild) {
  const required = tasks.filter((t) => inSuite(s, t)).length
  return [build, ...Object.keys(snapshot.info)]
    .map((id) => summary(id, s))
    .filter((r) => r.tasks === required)
    .sort((a, b) => b.score - a.score || a.cost - b.cost)
}
export function compare(id: string, other: string, suite: Suite) {
  return tasks
    .filter((t) => inSuite(suite, t))
    .map((t) => {
      const group = (h: string) => runs.filter((r) => r.id === h && r.task === t.task)
      return { task: t.task, main: group(id), peer: group(other) }
    })
}

export function frontier<K extends string, T extends { score: number } & Record<K, number>>(
  rows: T[],
  metric: K,
) {
  return rows
    .filter(
      (r) =>
        !rows.some(
          (other) =>
            other.score >= r.score &&
            other[metric] <= r[metric] &&
            (other.score > r.score || other[metric] < r[metric]),
        ),
    )
    .sort((a, b) => a[metric] - b[metric])
}

// Assign the actual trials once. Recomputing a bucket with division for
// counts and inequalities for drill-down can disagree at decimal boundaries.
export function histogram<T>(rows: T[], count: number, value: (row: T) => number) {
  if (!rows.length || count < 1) return []
  const values = rows.map(value)
  const min = Math.min(...values)
  const max = Math.max(...values)
  if (min === max) return [{ min, max, items: rows }]
  const width = (max - min) / count
  return Array.from({ length: count }, (_, i) => {
    const start = min + i * width
    const last = i === count - 1
    const end = last ? max : min + (i + 1) * width
    const items = rows.filter((_, j) => values[j] >= start && (last || values[j] < end))
    return { min: start, max: end, items }
  })
}

export type Ranked = { id: string; score: number; cost: number | null; count: number }
export type Point = { id: string } & Record<Metric, number>
export const harnessName = (id: string) => (localNames[id] ? 'Oxen' : name(id))

export function standings(rows: Ranked[], official: boolean) {
  if (official)
    return Object.entries(snapshot.info)
      .map(([id, h]) => ({ id, ...h, place: h.rank }))
      .sort((a, b) => a.place - b.place || b.score - a.score || a.cost - b.cost)
  return rows.map((r, i) => ({ ...r, place: i + 1 }))
}

export function breakdown(other: string, suite: Suite, metric: Metric, build: Build = latestBuild) {
  const rows = compare(build, other, suite).map(({ task, main, peer }) => {
    const a = mean(main.map((r) => r[metric])),
      b = mean(peer.map((r) => r[metric]))
    return { task, a, b, difference: metric === 'score' ? b - a : a - b }
  })
  const worst = rows
    .filter((t) => t.difference > 0)
    .sort((a, b) => b.difference - a.difference)
    .at(0)
  return { rows, worst }
}

export function peerTask(id: string, index: number) {
  const [passes, nano, input, cached, output] = snapshot.cells[id][index]
  return {
    passes,
    count: 3,
    score: passes / 3,
    cost: nano / 3e9,
    input: input / 3,
    uncached: (input - cached) / 3,
    output: output / 3,
  }
}

function taskMetrics(trials: Run[]) {
  const complete = trials.length > 0 && trials.every(hasUsage)
  const value = (key: Axis) => (complete ? mean(trials.map((r) => r[key])) : null)
  const passes = trials.filter((r) => r.score).length
  return {
    passes,
    count: trials.length,
    score: trials.length ? passes / trials.length : 0,
    cost: value('cost'),
    input: value('input'),
    uncached: value('uncached'),
    output: value('output'),
  }
}

// Compare peers on precisely the tasks Oxen has graded. A task contributes
// once within a suite, regardless of how many attempts have finished.
export function suiteResults(report: HarborReport | undefined, suite: Suite) {
  const batch = report?.batch
  const items = local.filter((r) => r.id === report?.id && inSuite(suite, r))
  const tasks = snapshot.catalog
    .map((task, index) => {
      const trials = items.filter((r) => r.task === task.task)
      const metrics = taskMetrics(trials)
      const { passes } = metrics
      const interrupted = trials.filter((r) => snapshot.traces[r.key].interrupted).length
      const status = batch?.excluded.includes(task.task)
        ? 'Excluded'
        : batch?.pending.includes(task.task)
          ? 'In progress'
          : batch?.ungraded.includes(task.task)
            ? 'Ungraded'
            : !trials.length
              ? 'Queued'
              : !passes
                ? 'Failed'
                : passes === trials.length
                  ? 'Passed'
                  : 'Mixed'
      return { ...task, index, trials, passes, metrics, status, interrupted }
    })
    .filter((t) => inSuite(suite, t))
  const eligible = tasks.filter((t) => t.status !== 'Excluded')
  const scored = tasks.filter((t) => t.trials.length)
  const groups = [...new Set(scored.map((t) => t.suite))].map((s) =>
    scored.filter((t) => t.suite === s),
  )
  function macro<T>(suites: T[][], value: (task: T) => number) {
    return mean(suites.map((suite) => mean(suite.map(value))))
  }
  const missingUsage = items.filter((r) => !hasUsage(r)).length
  // Preserve suite and task weights when averaging the available telemetry.
  const measuredGroups = groups
    .map((group) => group.map((t) => t.trials.filter(hasUsage)).filter((rows) => rows.length))
    .filter((group) => group.length)
  const measured = (metric: 'cost' | 'output') =>
    measuredGroups.length
      ? macro(measuredGroups, (rows) => mean(rows.map((r) => r[metric])))
      : undefined
  const measuredCost = measured('cost')
  const ids = report && scored.length ? [report.id, ...Object.keys(snapshot.info)] : []
  // For the frontier both axes and all peers must cover the same tasks.
  const complete = groups
    .map((g) => g.filter((t) => t.metrics.cost !== null))
    .filter((g) => g.length)
  const chartTasks = complete.flat()
  const plot: Point[] = chartTasks.length
    ? ids.map((id) => {
        const value = (key: Metric) =>
          macro(complete, (task) =>
            id === report?.id ? task.metrics[key]! : peerTask(id, task.index)[key],
          )
        return {
          id,
          score: value('score'),
          cost: value('cost'),
          input: value('input'),
          uncached: value('uncached'),
          output: value('output'),
        }
      })
    : []
  const table = ids
    .map((id) => {
      const own = id === report?.id
      const score = macro(groups, (t) => (own ? t.metrics.score : peerTask(id, t.index).score))
      const cost = own
        ? missingUsage
          ? null
          : (measuredCost ?? null)
        : macro(groups, (t) => peerTask(id, t.index).cost)
      return { id, score, cost, count: own ? items.length : scored.length * 3 }
    })
    .sort(
      (a, b) =>
        Math.round((b.score - a.score) * 1e10) || (a.cost ?? Infinity) - (b.cost ?? Infinity),
    )
  return {
    id: report?.id,
    tasks,
    eligible,
    planned: eligible.length * (batch?.attempts ?? 0),
    items,
    scored,
    chartTasks,
    plot,
    table,
    graded: scored.length,
    cost: measuredCost,
    missingUsage,
    output: measured('output'),
    passes: items.filter((r) => r.score).length,
    count: items.length,
  }
}

export type SuiteView = ReturnType<typeof suiteResults>
export type SuiteTask = SuiteView['tasks'][number]

export function batchBreakdown(view: SuiteView, other: string, metric: Metric) {
  const rows = view.scored
    .flatMap((t) => {
      const a = t.metrics[metric]
      if (a === null) return []
      const b = peerTask(other, t.index)[metric]
      return [{ task: t.task, a, b, difference: metric === 'score' ? b - a : a - b }]
    })
    .sort((a, b) => b.difference - a.difference || a.task.localeCompare(b.task))
  return { rows, worst: rows.find((r) => r.difference > 0) }
}
