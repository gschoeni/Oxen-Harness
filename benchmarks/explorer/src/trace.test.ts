import { expect, test } from 'vitest'
import { local, snapshot, type Step } from './stats'
import { buildTrace, parseRecording, matches, activity, failureNotes } from './trace'

const run = local[0]

test('verifier notes distinguish failed recordings without labeling successful runs', () => {
  const failures = local.filter((r) => !r.score)
  expect(local.filter((r) => r.score && failureNotes[r.key])).toEqual([])
  for (const r of failures) {
    const note = failureNotes[r.key]
    expect(note?.trim()).toBeTruthy()
    if (r.id === 'repeat') expect(note).toMatch(/already been consumed/)
    else if (snapshot.traces[r.key].interrupted) expect(note).toMatch(/rate limit/i)
    else if (r.task === 'cancel-async-tasks') expect(note).toMatch(/cleanup/i)
    else if (r.id === 'candidate') expect(note).toMatch(/open/i)
    else expect(note).toMatch(/Trio/)
  }
})

test('suite diagnoses are attached to the reviewed attempt only', () => {
  expect(failureNotes['tomlkit-toml-table-converters__wCEg46C']).toContain('529')
  expect(failureNotes['tomlkit-toml-table-converters__retry']).toBeUndefined()
  expect(failureNotes['extract-moves-from-video__GQGDPgj']).toMatch(/time limit/)
  expect(failureNotes['awilix-async-container-initializ__McRYqEk']).toMatch(/parent/)
})

const calls: Step[] = [
  [3, 'read_file', 'run.py', 'Returned', 5],
  [3, 'run_shell', 'python', 'Exit 1', 8],
  [4, 'edit_file', 'run.py', 'Returned', 4],
  [6, 'run_shell', 'pytest', 'Exit 0', 2],
]
function recording() {
  return {
    schema_version: 'ATIF-v1.6',
    final_metrics: {
      total_prompt_tokens: run.input,
      total_completion_tokens: run.output,
      total_cached_tokens: run.cached,
    },
    steps: [
      { step_id: 1, source: 'system', message: 'Instructions' },
      { step_id: 2, source: 'user', message: 'Fix the test' },
      {
        step_id: 3,
        source: 'agent',
        message: 'Looking at the file.',
        tool_calls: [
          { function_name: 'read_file', tool_call_id: 'a', arguments: { path: 'run.py' } },
          {
            function_name: 'run_shell',
            tool_call_id: 'b',
            arguments: { command: 'python fail.py' },
          },
        ],
        observation: {
          results: [
            { source_call_id: 'b', content: 'exit one' },
            { source_call_id: 'a', content: 'hello' },
          ],
        },
      },
      {
        step_id: 4,
        source: 'agent',
        message: '',
        tool_calls: [
          { function_name: 'edit_file', tool_call_id: 'a', arguments: { path: 'run.py' } },
        ],
        observation: { results: [{ source_call_id: 'a', content: 'done' }] },
      },
      {
        step_id: 5,
        source: 'user',
        message: '<background-task-result id="1">ok</background-task-result>',
      },
      {
        step_id: 6,
        source: 'agent',
        message: '',
        tool_calls: [
          { function_name: 'run_shell', tool_call_id: 'c', arguments: { command: 'pytest' } },
        ],
        observation: { results: [{ source_call_id: 'c', content: 'ok' }] },
      },
      { step_id: 7, source: 'agent', message: 'Tests passed.' },
    ],
  }
}

test('keeps actual messages in order and groups tool-only rounds between them', () => {
  const raw = parseRecording(JSON.stringify(recording()), run, calls)
  const trace = buildTrace(calls, raw)
  expect(trace.messages.map((m) => [m.role, m.calls.length])).toEqual([
    ['system', 0],
    ['user', 0],
    ['agent', 3],
    ['background', 0],
    ['agent', 1],
    ['agent', 0],
  ])
  expect(trace.messages.at(-1)?.text).toBe('Tests passed.')
  expect(trace.calls.map((c) => c.output)).toEqual(['hello', 'exit one', 'done', 'ok'])
  expect(trace.calls.filter((c) => matches(c, 'FAIL.py')).map((c) => c.number)).toEqual([2])
  expect(trace.calls.filter((c) => matches(c, 'exit one')).map((c) => c.number)).toEqual([2])
  expect(trace.messages.flatMap((m) => m.calls)).toEqual(trace.calls)
  expect(activity(trace.messages[2].calls)).toContain('1 command')
})
test('rejects unrelated or malformed traces instead of mislabeling a trial', () => {
  const input = recording()
  const parse = (value: unknown) => parseRecording(JSON.stringify(value), run, calls)
  expect(() => parse(null)).toThrow(/ATIF/)
  expect(() => parseRecording('not a file', run, calls)).toThrow(/JSON/)
  expect(() => parse({ ...input, final_metrics: {} })).toThrow(/match/)
  expect(() => parse({ ...input, steps: input.steps.slice(0, 3) })).toThrow(/match/)
  input.steps[2].tool_calls![0].function_name = 'write_file'
  expect(() => parse(input)).toThrow(/match/)
})
test('all offline run summaries preserve every call without inventing assistant text', () => {
  for (const r of local) {
    const steps = snapshot.traces[r.key].steps
    const data = buildTrace(steps)
    expect(data.calls).toHaveLength(steps.length)
    expect(data.messages.flatMap((m) => m.calls)).toEqual(data.calls)
    expect(data.messages.every((m) => !m.text)).toBe(true)
    expect(data.calls.every((c) => !c.output && !c.args)).toBe(true)
  }
})

test('matches withheld tool names while still requiring the recorded step and tool category', () => {
  const input = recording()
  const hidden: Step[] = [[3, 'other', '', 'Tool error', 5], ...calls.slice(1)]
  const first = input.steps[2].tool_calls![0]
  const parse = () => parseRecording(JSON.stringify(input), run, hidden)
  expect(parse).toThrow(/match/)
  for (const name of ['retrieve_original', 'shell', 'private-helper']) {
    first.function_name = name
    const raw = parse()
    expect(buildTrace(hidden, raw).calls[0].tool).toBe(name)
    expect(buildTrace(hidden).calls[0].tool).toBe('other')
  }
  input.steps[2].step_id = 21
  expect(parse).toThrow(/match/)
})
