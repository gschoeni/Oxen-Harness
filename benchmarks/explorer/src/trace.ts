import { failed, snapshot, type Run, type Step } from './stats'
import publishedTools from './toolNames.json'

export const toolNames: Record<string, string> = Object.assign(
  Object.create(null),
  publishedTools,
  {
    other: 'Other tool',
  },
)

// Reviewed summaries of the private verifier reports. Tie each to a recording,
// since attempts at the same task failed for different reasons.
const unclosedIterators =
  'The response closed, but Trio reported that both aiter_bytes and aiter_raw were still open after a decoding error.'
export const failureNotes: Partial<Record<string, string>> = {
  'awilix-async-container-initializ__McRYqEk':
    'Initializing a child scope before its parent left the parent initialization incomplete.',
  'bn-fit-modify__27fshow': 'The learned network structure differed from the expected graph.',
  'cliffy-config-file-parsing__KYdyh7d':
    'Parsing a nested configuration object produced the wrong result.',
  'configure-git-webserver__8JHXzbd':
    'The verifier received HTTP 404 from the deployed site after the service setup changed.',
  'csstree-shorthand-expansion-comp__VfyjQnB':
    'Five shorthand checks disagreed on the canonical output, including the default background size.',
  'dateutil-rfc5545-timezone-intero__2uT4C5T':
    'Reconstructing the timezone from its representation tried to call a module as a function.',
  'effect-sse-httpapi-streaming__ZmyvnuX':
    'The response helper returned an object without the expected HTTP status.',
  'etree-xml-diff-patch__2MbPQSp':
    'The serialized patch operation differed from the expected format.',
  'expr-try-catch-errors__uBkfgrR':
    'The retry behavior outside its permitted context differed from the expected error handling.',
  'extract-elf__KiSBno5': 'None of the extracted addresses matched the reference addresses.',
  'extract-moves-from-video__GQGDPgj':
    'The agent reached the time limit without saving the requested moves file.',
  'gpt2-codegolf__3gv5SA9':
    'The agent reached the time limit without saving the requested program.',
  'large-scale-text-editing__dVnbX5m':
    'The editing script ran locally but lacked the required save-and-quit command.',
  'tomlkit-toml-table-converters__wCEg46C':
    'Four consecutive HTTP 529 overload responses exhausted the retry limit after 113 steps.',
  'httpx-streaming-json-iteration__Y5pJMrZ':
    'JSON iteration closed the response but cached the whole stream. Byte and text readers could replay data that had already been consumed.',
  'httpx-streaming-json-iteration__ZXY2Tyr':
    'The response closed, but Trio reported that the underlying aiter_raw iterator was still open after a decoding error.',
  'httpx-streaming-json-iteration__XERtNCQ': unclosedIterators,
  'httpx-streaming-json-iteration__iQweasU': unclosedIterators,
  'httpx-streaming-json-iteration__b2EcQCt':
    'Invalid input left the response open on asyncio and Trio, and when reading line-delimited JSON synchronously.',
  'cancel-async-tasks__MdxBZMt':
    'With a third job waiting, neither active job finished cleanup after the interrupt.',
  'tomlkit-toml-table-converters__btBMq2p':
    'Six consecutive rate limits stopped the run before the agent committed its changes.',
}

// The pilot uses the text-only Oxen ATIF exporter. Keep the parsed object
// intact for JSON inspection, including fields the conversation doesn't need.
interface Invocation {
  function_name: string
  tool_call_id: string
  arguments: Record<string, unknown>
}
interface RecordedStep {
  step_id: number
  source: 'system' | 'user' | 'agent'
  message: string
  tool_calls?: Invocation[]
  observation?: { results: { source_call_id: string; content: string }[] }
}
export interface Recording {
  schema_version: string
  steps: RecordedStep[]
  final_metrics: {
    total_prompt_tokens: number
    total_cached_tokens: number
    total_completion_tokens: number
  }
}
export interface Call {
  number: number
  step: number
  tool: string
  target: string
  result: string
  bytes: number
  issue: boolean
  edit: boolean
  id?: string
  args?: Invocation['arguments']
  output?: string
}
interface Message {
  role: RecordedStep['source'] | 'background'
  text: string
  step: number
  calls: Call[]
}

export function parseRecording(
  text: string,
  run: Run,
  expected = snapshot.traces[run.key].steps,
): Recording {
  let value: Recording
  try {
    value = JSON.parse(text)
  } catch {
    throw new Error('Could not read this JSON file.')
  }
  const invalid = new Error('Expected an Oxen ATIF trajectory.json file.')
  const mismatch = new Error('This recording does not match the selected trial.')
  if (value?.schema_version !== 'ATIF-v1.6' || !Array.isArray(value.steps)) throw invalid
  const metrics = value.final_metrics
  if (
    metrics?.total_prompt_tokens !== run.input ||
    metrics.total_completion_tokens !== run.output ||
    metrics.total_cached_tokens !== run.cached
  )
    throw mismatch
  let index = 0
  for (const step of value.steps) {
    if (
      !Number.isInteger(step?.step_id) ||
      !['user', 'system', 'agent'].includes(step.source) ||
      typeof step.message !== 'string' ||
      !Array.isArray(step.tool_calls ?? [])
    )
      throw invalid
    for (const call of step.tool_calls ?? []) {
      const entry = expected[index++]
      if (typeof call?.function_name !== 'string' || !call.function_name) throw invalid
      // The portable trace deliberately withholds unreviewed names. Compare
      // the same public category before showing the private recording.
      const tool = Object.hasOwn(publishedTools, call.function_name) ? call.function_name : 'other'
      if (!entry || step.step_id !== entry[0] || tool !== entry[1]) throw mismatch
      if (
        typeof call.tool_call_id !== 'string' ||
        !call.arguments ||
        typeof call.arguments !== 'object'
      )
        throw invalid
    }
    if (
      step.observation &&
      (!Array.isArray(step.observation.results) ||
        step.observation.results.some(
          (r) => typeof r?.source_call_id !== 'string' || typeof r.content !== 'string',
        ))
    )
      throw invalid
  }
  if (index !== expected.length) throw mismatch
  return value
}

export function buildTrace(steps: Step[], recording?: Recording) {
  const calls: Call[] = steps.map((s, i) => ({
    number: i + 1,
    step: s[0],
    tool: s[1],
    target: s[2],
    result: s[3],
    bytes: s[4],
    issue: failed(s),
    edit: ['write_file', 'edit_file'].includes(s[1]),
  }))
  const messages: Message[] = []
  if (!recording) {
    // Group the safe snapshot by ATIF step. No synthesized dialogue.
    for (const call of calls) {
      const previous = messages.at(-1)
      if (previous?.step === call.step) previous.calls.push(call)
      else messages.push({ role: 'agent', text: '', step: call.step, calls: [call] })
    }
    return { messages, calls }
  }
  let index = 0
  for (const step of recording.steps) {
    const role =
      step.source === 'user' && step.message.startsWith('<background-task-result')
        ? 'background'
        : step.source
    const previous = messages.at(-1)
    const group: Message =
      role === 'agent' && !step.message.trim() && previous?.role === 'agent'
        ? previous
        : { role, text: step.message, step: step.step_id, calls: [] }
    if (group !== previous) messages.push(group)
    // IDs are scoped to one model response, and parallel results can arrive out of order.
    for (const raw of step.tool_calls ?? []) {
      const call = calls[index++]
      call.tool = raw.function_name
      call.id = raw.tool_call_id
      call.args = raw.arguments
      call.output = step.observation?.results.find((r) => r.source_call_id === call.id)?.content
      group.calls.push(call)
    }
  }
  return { messages, calls }
}

export function matches(call: Call, query: string) {
  if (!query.trim()) return true
  return [
    call.number,
    call.step,
    call.id,
    call.tool,
    toolNames[call.tool],
    call.target,
    call.result,
    call.output,
    JSON.stringify(call.args),
  ]
    .join(' ')
    .toLowerCase()
    .includes(query.trim().toLowerCase())
}
export function activity(calls: Call[]) {
  const counts = new Map<string, number>()
  for (const call of calls) {
    const category = call.edit
      ? 'edit'
      : call.tool === 'read_file'
        ? 'file read'
        : call.tool === 'run_shell'
          ? 'command'
          : call.tool.includes('files')
            ? 'search'
            : 'task action'
    counts.set(category, (counts.get(category) ?? 0) + 1)
  }
  return [...counts]
    .map(([k, n]) => n + ' ' + k + (n === 1 ? '' : k === 'search' ? 'es' : 's'))
    .join(' · ')
}
