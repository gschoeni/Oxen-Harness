import { describe, expect, it } from 'vitest'
import { appendEvents, emptyChat, groupReplies, readEvents } from './liveStream'

describe('live conversations', () => {
  it('groups tool-only steps under their message and keeps interruptions in order', () => {
    const call = { id: 'a', name: 'read_file', args: '{}' }
    const first = { text: 'Checking.', calls: [call], status: 200 }
    const next = { text: '', calls: [call], status: 200 }
    const groups = groupReplies([first, next, { text: '', calls: [], status: 502 }, next, first])
    expect(groups.map((g) => [g.step, g.text, g.calls.length, g.error])).toEqual([
      [1, 'Checking.', 2, undefined],
      [3, '', 0, 502],
      [4, '', 1, undefined],
      [5, 'Checking.', 1, undefined],
    ])
    expect(first.calls).toHaveLength(1)
  })
  it('joins split UTF-8, partial lines and multiple records without mixing turns', async () => {
    const events = [
      { type: 'task', text: 'Question', attempt: 1, started: 12 },
      { type: 'turn' },
      { type: 'text', text: 'A 🏔️' },
      { type: 'text', text: ' lake' },
      { type: 'end', status: 200 },
      { type: 'turn' },
      { type: 'text', text: 'Next' },
    ]
    const bytes = new TextEncoder().encode(events.map((e) => JSON.stringify(e) + '\n').join(''))
    const stream = new ReadableStream({
      start(controller) {
        for (const byte of bytes) controller.enqueue(Uint8Array.of(byte))
        controller.close()
      },
    })
    let chat = emptyChat
    await readEvents(stream, (batch) => {
      chat = appendEvents(chat, batch)
    })
    expect(chat.turns.map((t) => t.text)).toEqual(['A 🏔️ lake', 'Next'])
    expect(emptyChat.turns).toEqual([])
    expect(chat.task).toBe('Question')
  })
  it('keeps parallel outputs on the right invocation when a later round reuses its ID', () => {
    const turn = { type: 'turn' }
    const call = { type: 'call', id: 'a', name: 'read_file', args: '{"path":"notes"}' }
    const before = appendEvents(emptyChat, [
      turn,
      call,
      { ...call, id: 'b' },
      { type: 'end', status: 200 },
    ])
    const after = appendEvents(before, [
      { type: 'result', id: 'b', text: 'second' },
      { type: 'result', id: 'a', text: 'first' },
      turn,
      call,
      { type: 'end', status: 200 },
      { type: 'result', id: 'a', text: 'third' },
    ])
    expect(after.turns.flatMap((t) => t.calls.map((c) => c.output))).toEqual([
      'first',
      'second',
      'third',
    ])
    expect(before.turns[0].calls[0].output).toBeUndefined()
    expect(appendEvents(after, [{ type: 'limit' }]).limited).toBe(true)
  })
  it('rejects malformed events and torn final lines', async () => {
    expect(() => appendEvents(emptyChat, [{ type: 'text', text: {} }])).toThrow()
    await expect(readEvents(new Response('{"type":"turn"}').body!, () => {})).rejects.toThrow()
  })
})
