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
  input: number,
  cached: number,
  output: number,
]
export const snapshot: {
  date: string
  version: string
  catalog: Task[]
  info: Record<string, BoardEntry>
  links: Record<string, [string, number, string]>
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
export const title = (id: string) => descriptions[id]?.[0] ?? id
export const buildLabels = { repeat: 'Latest run', candidate: 'Previous run' }
export type Build = keyof typeof buildLabels
export const previous = { repeat: 'candidate', candidate: 'oxen' } as const
export const localNames: Record<string, string> = {
  repeat: 'Oxen',
  candidate: 'Oxen previous',
  oxen: 'Oxen baseline',
  'wire-probe': 'Wire probe',
  'short-prompt': 'Short prompt',
}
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
  const uncached = input - cached
  const cost = (uncached * 0.13 + cached * 0.002 + output * 0.59) / 1e6
  return { id, key, suite, task, score, input, cached, uncached, output, cost }
}
export type Run = ReturnType<typeof trial>
// report.py writes identifiers with no commas and empty rewards for ungraded rows.
const pilot = [repeatCsv, csv]
  .flatMap((text) => text.trim().split(/\r?\n/).slice(1))
  .flatMap((line) => {
    const [id, key, path, reward, input, cached, output] = line.split(',')
    return reward ? [trial([id, key, path, +reward, +input, +cached, +output])] : []
  })
export const runs = [...pilot, ...snapshot.extra.map(trial)]
export const local = runs.filter((r) => snapshot.traces[r.key])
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
export function rank(s: Suite, build: Build = 'repeat') {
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

export function standings(rows: Summary[], official: boolean) {
  if (official)
    return Object.entries(snapshot.info)
      .map(([id, h]) => ({ id, ...h, place: h.rank }))
      .sort((a, b) => a.place - b.place || b.score - a.score || a.cost - b.cost)
  return rows.map((r, i) => ({ ...r, place: i + 1 }))
}

export function breakdown(other: string, suite: Suite, metric: Metric, build: Build = 'repeat') {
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
