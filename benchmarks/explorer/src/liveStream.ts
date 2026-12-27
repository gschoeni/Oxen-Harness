export interface LiveCall {
  id: string
  name: string
  args: string
  output?: string
}

export interface Turn {
  text: string
  calls: LiveCall[]
  status?: number
}

export interface ReplyGroup {
  step: number
  text: string
  calls: LiveCall[]
  error?: number
}

// Preserve the raw step numbers for the trace, but keep long tool sequences
// with the assistant message that introduced them.
export function groupReplies(turns: Turn[]) {
  const groups: ReplyGroup[] = []
  turns.forEach(({ text, calls, status }, index) => {
    const error = status !== 200 ? status : undefined
    const last = groups.at(-1)
    if (!last || text || error || last.error)
      groups.push({ step: index + 1, text, calls: [...calls], error })
    else last.calls.push(...calls)
  })
  return groups
}

interface Chat {
  task: string
  attempt: number
  started: number
  limited: boolean
  turns: Turn[]
}

export const emptyChat: Chat = { task: '', started: 0, attempt: 0, limited: false, turns: [] }

// A result is sent with the next request, before that request's turn.
// Earlier turns keep their identity so the UI only has to repaint the tail.
export function appendEvents(previous: Chat, events: unknown[]): Chat {
  const turns = previous.turns.slice()
  const chat = { ...previous, turns }
  for (const raw of events) {
    const event = raw as Record<string, unknown>
    const last = turns.at(-1)
    const invalid = new Error('Unexpected live preview data')
    switch (event?.type) {
      case 'task':
        if (
          typeof event.text !== 'string' ||
          typeof event.attempt !== 'number' ||
          typeof event.started !== 'number'
        )
          throw invalid
        chat.task = event.text
        chat.started = event.started
        chat.attempt = event.attempt
        break
      case 'turn':
        turns.push({ text: '', calls: [] })
        break
      case 'text':
        if (!last || typeof event.text !== 'string') throw invalid
        turns[turns.length - 1] = { ...last, text: last.text + event.text }
        break
      case 'call': {
        const { id, name, args } = event
        if (!last || typeof id !== 'string' || typeof name !== 'string' || typeof args !== 'string')
          throw invalid
        turns[turns.length - 1] = { ...last, calls: [...last.calls, { id, name, args }] }
        break
      }
      case 'result': {
        const { id, text } = event
        if (!last || typeof id !== 'string' || typeof text !== 'string') throw invalid
        turns[turns.length - 1] = {
          ...last,
          calls: last.calls.map((c) => (c.id === id ? { ...c, output: text } : c)),
        }
        break
      }
      case 'end':
        if (!last || typeof event.status !== 'number') throw invalid
        turns[turns.length - 1] = { ...last, status: event.status }
        break
      case 'limit':
        chat.limited = true
        break
      default:
        throw invalid
    }
  }
  return chat
}

export async function readEvents(
  body: ReadableStream<Uint8Array>,
  accept: (batch: unknown[]) => void,
) {
  const reader = body.pipeThrough(new TextDecoderStream()).getReader()
  let pending = ''
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) break
      const lines = (pending + value).split('\n')
      pending = lines.pop() ?? ''
      if (lines.length) accept(lines.map((line) => JSON.parse(line)))
    }
    if (pending) throw new Error('Incomplete live preview')
  } finally {
    await reader.cancel()
  }
}
