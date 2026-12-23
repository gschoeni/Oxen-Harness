import { expect, test } from 'vitest'
import {
  standings,
  gap,
  compare,
  frontier,
  runs,
  local,
  snapshot,
  histogram,
  summary,
  rank,
} from './stats'

test('reproduces the matched pilot, including task and suite weighting', () => {
  const rows = rank('all')
  expect(rows).toHaveLength(26)
  const oxen = rows.find((r) => r.id === 'candidate')!
  expect(oxen).toMatchObject({ score: 0.75, passes: 13, count: 14 })
  expect(oxen.cost).toBeCloseTo(0.04389499783, 9)
  expect(oxen.output).toBeCloseTo(51908.875)
  expect(rows.find((r) => r.id === 'goose')?.score).toBeCloseTo(0.79166667)
  expect(summary('oxen', 'all').cost).toBeCloseTo(0.1316326018, 9)
  expect(summary('candidate', 'deep-swe').score).toBe(0.5)
  expect(summary('candidate', 'terminal-bench-2.1').score).toBe(1)
  expect(compare('candidate', 'goose', 'all')).toHaveLength(6)
})

test('excludes incomplete experiments and never treats missing grades as failures', () => {
  expect(local).toHaveLength(48)
  expect(snapshot.catalog).toHaveLength(195)
  expect(runs.filter((r) => r.id === 'claude-code')).toHaveLength(15)
  expect(snapshot.catalog.filter((t) => t.light)).toHaveLength(137)
  expect(new Set(runs.map((r) => r.key)).size).toBe(runs.length)
  for (const r of local) expect(snapshot.traces[r.key].steps.length).toBeGreaterThan(0)
  expect(rank('all').every((r) => r.tasks === 6)).toBe(true)
})

test('uses strict domination, preserves tied frontier points and bins the upper bound', () => {
  const sample = [
    { score: 0.5, cost: 1 },
    { score: 0.5, cost: 1 },
    { score: 0.5, cost: 3 },
    { score: 0.9, cost: 2 },
    { score: 0.7, cost: 2 },
  ]
  expect(frontier(sample, 'cost')).toEqual([sample[0], sample[1], sample[3]])
  expect(histogram([0, 1, 2, 3, 4], 2).map((x) => x.count)).toEqual([2, 3])
  expect(histogram([9, 9], 3).reduce((n, x) => n + x.count, 0)).toBe(2)
})

test('labels public ties and keeps them separate from local ranks', () => {
  const publicRows = standings('all', true)
  expect(publicRows).toHaveLength(25)
  expect(publicRows.filter((r) => r.place === 1)).toHaveLength(15)
  expect(publicRows.some((r) => r.id === 'candidate')).toBe(false)
  expect(standings('all', false).find((r) => r.id === 'candidate')?.place).toBe(19)
})

test('finds the largest absolute shortfall for the selected metric, in the right direction', () => {
  const missed = gap('goose', 'all', 'score')
  expect(missed?.task).toBe('httpx-streaming-json-iteration')
  expect(missed?.difference).toBe(0.5)
  expect(gap('goose', 'terminal-bench-2.1', 'score')).toBeUndefined()
  expect(gap('goose', 'all', 'output')?.task).toBe('tomlkit-toml-table-converters')
  expect(gap('goose', 'terminal-bench-2.1', 'output')?.task).toBe('regex-log')
})
