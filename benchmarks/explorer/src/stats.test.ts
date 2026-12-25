import { expect, test } from 'vitest'
import {
  installReports,
  suiteResults,
  batchBreakdown,
  latestBuild,
  name,
  previous,
  type HarborReport,
  standings,
  breakdown,
  compare,
  frontier,
  runs,
  local,
  snapshot,
  histogram,
  summary,
  rank,
} from './stats'

test('new reports keep past rankings intact, group all attempts and ignore duplicates', () => {
  const trials = local.filter((r) => r.id === 'repeat')
  const report: HarborReport = {
    id: 'harbor-00000000000000000001',
    at: Date.UTC(2027, 0),
    kind: 'harbor',
    comparable: true,
    summary: { scored: 18, passes: 17, ungraded: 0 },
    rows: trials.map((r, i) => [
      r.task + '__new' + i,
      r.suite + '/' + r.task,
      r.score,
      r.input,
      r.cached,
      r.output,
    ]),
    traces: Object.fromEntries(
      trials.map((r, i) => [r.task + '__new' + i, snapshot.traces[r.key]]),
    ),
  }
  try {
    installReports([{ ...report, rows: report.rows.slice(0, 2) }])
    expect(latestBuild).toBe('repeat')
    expect(local).toHaveLength(68)
    installReports([{ ...report, comparable: false }])
    expect(latestBuild).toBe('repeat')
    installReports([{ ...report, at: Date.UTC(2026, 11, 21) }])
    expect(latestBuild).toBe('repeat')
    const subset = {
      ...report,
      id: 'harbor-00000000000000000002',
      at: report.at + 1,
      rows: report.rows.slice(0, 2),
      summary: { scored: 2, passes: 2, ungraded: 0 },
    }
    expect(installReports([subset, report])).toEqual([report])
    expect(latestBuild).toBe(report.id)
    expect(local).toHaveLength(84)
    installReports([report, report])
    expect(latestBuild).toBe(report.id)
    expect(previous[report.id]).toBe('repeat')
    expect(name(report.id)).toBe('Oxen')
    expect(name('repeat')).not.toBe('Oxen')
    expect(local).toHaveLength(84)
    expect(rank('all').find((r) => r.id === report.id)?.count).toBe(18)
    expect(rank('all').some((r) => r.id === 'repeat')).toBe(false)
    expect(summary('repeat', 'all').count).toBe(18)
    const replay: HarborReport = {
      ...report,
      comparable: false,
      rows: trials.map((r) => [
        r.key,
        r.suite + '/' + r.task,
        r.score,
        r.input,
        r.cached,
        r.output,
      ]),
    }
    expect(installReports([replay])).toEqual([])
    expect(installReports([{ ...replay, rows: [] }])).toHaveLength(1)
  } finally {
    installReports([])
  }
  expect(local).toHaveLength(66)
})

test('reproduces the matched pilot, including task and suite weighting', () => {
  const rows = rank('all', 'candidate')
  expect(rows).toHaveLength(26)
  const oxen = rows.find((r) => r.id === 'candidate')!
  expect(oxen).toMatchObject({ score: 0.75, passes: 13, count: 14 })
  expect(oxen.cost).toBeCloseTo(0.04389499783, 9)
  expect(oxen.output).toBeCloseTo(51908.875)
  expect(rows.find((r) => r.id === 'goose')?.score).toBeCloseTo(0.75)
  expect(summary('oxen', 'all').cost).toBeCloseTo(0.1316326018, 9)
  expect(summary('candidate', 'deep-swe').score).toBe(0.5)
  expect(summary('candidate', 'terminal-bench-2.1').score).toBe(1)
  expect(compare('candidate', 'goose', 'all')).toHaveLength(6)
})

test('ranks the fresh build alone and counts three new trials per task', () => {
  const rows = rank('all')
  expect(rows).toHaveLength(26)
  expect(rows.filter((r) => !snapshot.info[r.id]).map((r) => r.id)).toEqual(['repeat'])
  const pairs = compare('repeat', 'candidate', 'all')
  expect(pairs).toHaveLength(6)
  for (const { main, peer } of pairs) {
    expect(main).toHaveLength(3)
    expect(peer.length).toBeGreaterThan(0)
    expect(main.every((r) => snapshot.traces[r.key])).toBe(true)
  }
  const delta = breakdown('candidate', 'all', 'score').rows
  for (const { main, peer, task } of pairs) {
    expect(delta.find((r) => r.task === task)).toMatchObject({
      a: main.filter((r) => r.score).length / 3,
      b: peer.filter((r) => r.score).length / peer.length,
    })
  }
})

test('breaks the repeat run’s score tie with Claude Code by reference cost', () => {
  const rows = standings(rank('all'), false)
  const oxen = rows.find((r) => r.id === 'repeat')!
  const claude = rows.find((r) => r.id === 'claude-code')!
  expect(oxen).toMatchObject({ place: 8, passes: 17, count: 18 })
  expect(oxen.score).toBeCloseTo(11 / 12, 10)
  expect(oxen.cost).toBeCloseTo(0.05257993208, 9)
  expect(oxen.score).toBe(claude.score)
  expect(claude.cost).toBeLessThan(oxen.cost!)
  expect(claude.place).toBe(7)
})

test('excludes incomplete experiments and never treats missing grades as failures', () => {
  expect(local).toHaveLength(66)
  expect(snapshot.catalog).toHaveLength(195)
  expect(runs.filter((r) => r.id === 'claude-code')).toHaveLength(18)
  expect(snapshot.catalog.filter((t) => t.light)).toHaveLength(137)
  expect(new Set(runs.map((r) => r.key)).size).toBe(runs.length)
  for (const r of local) expect(snapshot.traces[r.key].steps.length).toBeGreaterThan(0)
  expect(rank('all').every((r) => r.tasks === 6)).toBe(true)
})

test('uses strict domination, preserves tied frontier points', () => {
  const sample = [
    { score: 0.5, cost: 1 },
    { score: 0.5, cost: 1 },
    { score: 0.5, cost: 3 },
    { score: 0.9, cost: 2 },
    { score: 0.7, cost: 2 },
  ]
  expect(frontier(sample, 'cost')).toEqual([sample[0], sample[1], sample[3]])
})

test('drill-downs partition the exact trials counted by a bar, even at decimal boundaries', () => {
  const bin = (values: number[], count: number) =>
    histogram(values, count, (v) => v).map((b) => b.items)
  expect(bin([0, 1, 2, 3, 4], 2)).toEqual([
    [0, 1],
    [2, 3, 4],
  ])
  expect(bin([9, 9], 3)).toEqual([[9, 9]])
  expect(bin([], 3)).toEqual([])
  const trials = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7]
  expect(bin(trials, 6).flat()).toEqual(trials)
  for (const metric of ['cost', 'input', 'output', 'uncached'] as const) {
    const runs = local.filter((r) => r.id === 'repeat').filter((r) => r.cost !== null)
    const bins = histogram(runs, 7, (r) => r[metric])
    expect(
      bins
        .flatMap((b) => b.items)
        .map((r) => r.key)
        .sort(),
    ).toEqual(runs.map((r) => r.key).sort())
  }
})

test('all matched rows link to a local trace or a public trial', () => {
  expect(Object.keys(snapshot.links)).toHaveLength(450)
  for (const r of runs) {
    expect(Boolean(snapshot.traces[r.key])).not.toBe(Boolean(snapshot.links[r.key]))
    expect(r.uncached).toBeGreaterThanOrEqual(0)
    expect(r.cost).toBeGreaterThan(0)
  }
})

test('labels public ties and keeps them separate from local ranks', () => {
  const publicRows = standings(rank('all'), true)
  expect(publicRows).toHaveLength(25)
  expect(publicRows.filter((r) => r.place === 1)).toHaveLength(15)
  expect(publicRows.some((r) => r.id === 'candidate')).toBe(false)
  expect(standings(rank('all', 'candidate'), false).find((r) => r.id === 'candidate')?.place).toBe(
    19,
  )
})

test('finds the largest absolute shortfall for the selected metric, in the right direction', () => {
  const missed = breakdown('goose', 'all', 'score', 'candidate').worst
  expect(missed?.task).toBe('httpx-streaming-json-iteration')
  expect(missed?.difference).toBeCloseTo(1 / 3)
  expect(breakdown('goose', 'terminal-bench-2.1', 'score', 'candidate').worst).toBeUndefined()
  expect(breakdown('goose', 'all', 'output', 'candidate').worst?.task).toBe(
    'tomlkit-toml-table-converters',
  )
  expect(breakdown('goose', 'terminal-bench-2.1', 'output', 'candidate').worst?.task).toBe(
    'regex-log',
  )
})

test('uses all three scored attempts per public task, including reused trials', () => {
  expect(summary('crush', 'all')).toMatchObject({ passes: 18, count: 18 })
  for (const [id, peer] of Object.entries(snapshot.info)) {
    const cells = snapshot.cells[id]
    expect(cells).toHaveLength(195)
    expect(cells.reduce((sum, [passes]) => sum + passes, 0)).toBe(peer.passes)
    expect(summary(id, 'all').count).toBe(18)
  }
})

test('suite results compare only graded tasks and never change pilot rankings', () => {
  const t = snapshot.catalog.find((t) => t.task === 'abs-stepped-slices')!
  const report: HarborReport = {
    id: 'harbor-01020304050607080910',
    kind: 'harbor',
    at: Date.UTC(2027, 0),
    comparable: false,
    batch: {
      attempts: 1,
      excluded: ['dna-insert'],
      pending: ['abs-module-cache-flags'],
      ungraded: ['adaptive-rejection-sampler'],
    },
    summary: { scored: 1, passes: 0, ungraded: 1 },
    rows: [['abs-stepped-slices__abc', 'deep-swe/abs-stepped-slices', 0, 90, 20, 12]],
    traces: { 'abs-stepped-slices__abc': { rounds: 2, checks: [], steps: [], interrupted: true } },
  }
  try {
    installReports([report])
    const view = suiteResults(report, 'all')
    expect(view.tasks).toHaveLength(195)
    expect(view.graded).toBe(1)
    expect(view.tasks.find((r) => r.task === t.task)).toMatchObject({
      status: 'Failed',
      interrupted: 1,
    })
    expect(view.output).toBe(12)
    expect(view.plot.find((r) => r.id === report.id)).toMatchObject({
      score: 0,
      input: 90,
      uncached: 70,
      output: 12,
    })
    const cell = snapshot.cells.goose[snapshot.catalog.indexOf(t)]
    expect(view.plot.find((r) => r.id === 'goose')?.output).toBe(cell[4] / 3)
    expect(batchBreakdown(view, 'goose', 'output').rows[0]).toMatchObject({
      task: t.task,
      a: 12,
      b: cell[4] / 3,
    })
    expect(view.table).toHaveLength(26)
    expect(view.table.find((r) => r.id === report.id)).toMatchObject({ score: 0, count: 1 })
    expect(view.table.find((r) => r.id === 'crush')?.score).toBe(
      snapshot.cells.crush[snapshot.catalog.indexOf(t)][0] / 3,
    )
    expect(view.tasks.filter((t) => t.status === 'Ungraded')).toHaveLength(1)
    expect(suiteResults(report, 'terminal-bench-2.1').table).toHaveLength(0)
    expect(local.find((r) => r.key === 'abs-stepped-slices__abc')?.score).toBe(0)
    expect(latestBuild).toBe('repeat')
  } finally {
    installReports([])
  }
})

test('missing token totals do not hide a verified zero or lower mean cost', () => {
  const key = 'abs-stepped-slices__a'
  const other = 'abs-stepped-slices__b'
  const report: HarborReport = {
    id: 'harbor-aaaabbbbccccddddeeee',
    kind: 'harbor',
    at: 100,
    comparable: false,
    batch: { attempts: 3, excluded: [], pending: [], ungraded: [] },
    summary: { passes: 1, scored: 2, ungraded: 0 },
    rows: [
      [key, 'deep-swe/abs-stepped-slices', 1, 90, 20, 12],
      [other, 'deep-swe/abs-stepped-slices', 0, null, null, null],
    ],
    traces: {
      [key]: { rounds: 1, steps: [], checks: [], interrupted: false },
      [other]: { rounds: 0, steps: [], checks: [], interrupted: true },
    },
  }
  try {
    installReports([report])
    const view = suiteResults(report, 'all')
    expect(view.count).toBe(2)
    expect(view.missingUsage).toBe(1)
    expect(view.plot).toEqual([])
    expect(batchBreakdown(view, 'goose', 'cost').rows).toEqual([])
    expect(batchBreakdown(view, 'goose', 'score').rows[0].a).toBe(0.5)
    expect(view.table.find((r) => r.id === report.id)).toMatchObject({ score: 0.5, cost: null })
    expect(view.output).toBe(12)
    expect(view.cost).toBeCloseTo((70 * 0.13 + 20 * 0.002 + 12 * 0.59) / 1e6, 10)
    expect(local.find((r) => r.key === other)?.cost).toBeNull()
  } finally {
    installReports([])
  }
})
