import { useState, useRef, useLayoutEffect, useMemo } from 'react'
import {
  Check,
  Copy,
  ArrowUp,
  ArrowDown,
  Braces,
  CircleAlert,
  ChevronRight,
  FilePenLine,
  FileSearch,
  Download,
  Search,
  Terminal,
  WrapText,
} from 'lucide-react'
import { type Call, matches, toolNames } from './trace'

export function CopyButton({ value, label }: { value: string; label: string }) {
  const [state, set] = useState<'idle' | 'copied' | 'error'>('idle')
  async function copy() {
    try {
      await navigator.clipboard.writeText(value)
      set('copied')
    } catch {
      set('error')
    }
  }
  return (
    <button
      className="trace-action"
      onClick={copy}
      onBlur={() => set('idle')}
      aria-label={'Copy ' + label}
      title={'Copy ' + label}
    >
      {state === 'copied' ? (
        <>
          <Check />
          Copied
        </>
      ) : state === 'error' ? (
        'Copy failed'
      ) : (
        <>
          <Copy />
          <span>Copy</span>
        </>
      )}
    </button>
  )
}
export function Payload({ label, value }: { label: string; value: string }) {
  return (
    <section className="payload">
      <div>
        <strong>{label}</strong>
        <CopyButton label={label.toLowerCase()} value={value} />
      </div>
      <pre tabIndex={0}>{value}</pre>
    </section>
  )
}

export type InspectStep = (step: number) => void
function ToolRow({
  call,
  inspect,
  selected,
}: {
  call: Call
  inspect: InspectStep
  selected: boolean
}) {
  const [open, toggle] = useState(false)
  const item = useRef<HTMLDetailsElement>(null)
  useLayoutEffect(() => {
    if (!selected || !item.current) return
    item.current.open = true
    item.current.scrollIntoView({ block: 'start' })
    item.current.querySelector('summary')?.focus({ preventScroll: true })
  }, [selected])
  const Icon = call.tool === 'run_shell' ? Terminal : call.edit ? FilePenLine : FileSearch
  const label = toolNames[call.tool] ?? call.tool
  const subject = call.args?.command ?? call.args?.path ?? call.args?.pattern
  const target = typeof subject === 'string' ? subject.split('\n')[0] : call.target
  return (
    <details
      ref={item}
      className={selected ? 'focal' : ''}
      onToggle={(e) => toggle(e.currentTarget.open)}
    >
      <summary>
        <span>{call.number}</span>
        <Icon size={15} />
        <span>
          {label} <code>{target}</code>
        </span>
        <small className={call.issue ? 'negative' : ''}>
          {call.issue ? <CircleAlert size={13} /> : <Check size={13} />}
          {call.result}
        </small>
        <ChevronRight className="twist" size={14} />
      </summary>
      {open && (
        <div className="call-detail">
          <div className="split wrap">
            <span>
              Step {call.step} · {call.tool} · {call.bytes.toLocaleString()} bytes
            </span>
            <button className="trace-action" onClick={() => inspect(call.step)}>
              <Braces />
              Step JSON
            </button>
          </div>
          {call.args ? (
            <>
              <Payload label="Arguments" value={JSON.stringify(call.args, null, 2)} />
              {call.output !== undefined ? (
                <Payload label="Result" value={call.output || '(empty output)'} />
              ) : (
                <p>No result was recorded.</p>
              )}
              {call.id && <code className="call-id">{call.id}</code>}
            </>
          ) : (
            <p>Open the original recording to see the arguments and output.</p>
          )}
        </div>
      )}
    </details>
  )
}
export function CallList({
  calls,
  inspect,
  selected,
}: {
  calls: Call[]
  inspect: InspectStep
  selected?: number
}) {
  return (
    <div className="calls">
      {calls.map((call) => (
        <ToolRow
          call={call}
          key={call.number}
          inspect={inspect}
          selected={selected === call.number}
        />
      ))}
    </div>
  )
}

export function Timeline({ calls, jump }: { calls: Call[]; jump: (n: number) => void }) {
  const [cursor, setCursor] = useState(0)
  return (
    <div className="timeline" role="toolbar" aria-label="Tool activity overview">
      {calls.map((c, i) => (
        <button
          key={i}
          className={c.issue ? 'error' : c.edit ? 'edit' : ''}
          title={c.number + '. ' + (toolNames[c.tool] ?? c.tool) + ' · ' + c.result}
          aria-label={'Go to tool call ' + c.number}
          tabIndex={i === cursor ? 0 : -1}
          onFocus={() => setCursor(i)}
          onKeyDown={(e) => {
            const next: Record<string, number> = {
              ArrowLeft: i - 1,
              ArrowRight: i + 1,
              Home: 0,
              End: calls.length - 1,
            }
            if (!(e.key in next)) return
            e.preventDefault()
            const target = e.currentTarget.parentElement?.children[next[e.key]]
            if (target instanceof HTMLButtonElement) target.focus()
          }}
          onClick={() => jump(c.number)}
        />
      ))}
    </div>
  )
}
function Find({
  value,
  change,
  placeholder,
}: {
  value: string
  change: (s: string) => void
  placeholder: string
}) {
  return (
    <label className="search">
      <Search size={15} />
      <input
        type="search"
        aria-label={placeholder}
        placeholder={placeholder}
        value={value}
        onChange={(e) => change(e.target.value)}
      />
    </label>
  )
}

export function ToolExplorer({
  calls,
  inspect,
  hidden,
  start,
}: {
  calls: Call[]
  inspect: InspectStep
  hidden: boolean
  start?: number | 'Issues' | 'Edits'
}) {
  const [filter, setFilter] = useState(typeof start === 'string' ? start : 'All')
  const [query, search] = useState('')
  const [selected, focus] = useState(typeof start === 'number' ? start : undefined)
  const visible = calls.filter(
    (c) => (filter === 'All' || (filter === 'Issues' ? c.issue : c.edit)) && matches(c, query),
  )
  return (
    <div className="tool-explorer" hidden={hidden}>
      <div className="tool-filters">
        <Timeline
          calls={calls}
          jump={(n) => {
            search('')
            setFilter('All')
            focus(n)
          }}
        />
        <div className="toolbar">
          <div className="segments">
            {['All', 'Issues', 'Edits'].map((v) => (
              <button
                key={v}
                aria-pressed={filter === v}
                onClick={() => {
                  setFilter(v)
                  focus(undefined)
                }}
              >
                {v}
              </button>
            ))}
          </div>
          <Find value={query} change={search} placeholder="Search calls" />
        </div>
        <div className="muted">
          {visible.length} of {calls.length} calls · Nonzero exits can be intentional.
        </div>
      </div>
      <CallList calls={visible} inspect={inspect} selected={selected} />
      {!visible.length && <p className="empty">No calls match these filters.</p>}
    </div>
  )
}

function download(value: string, filename: string) {
  const url = URL.createObjectURL(new Blob([value], { type: 'application/json' }))
  const link = document.createElement('a')
  link.href = url
  link.download = filename
  link.click()
  URL.revokeObjectURL(url)
}

// Only the active match needs markup. An entire recording can contain
// hundreds of thousands of tokens, so keep the rest in two text nodes.
export function JsonView({
  value,
  filename,
  step,
  full,
}: {
  value: unknown
  filename: string
  step?: number
  full: () => void
}) {
  const text = useMemo(() => JSON.stringify(value, null, 2), [value])
  const [query, setQuery] = useState('')
  const [position, move] = useState(0)
  const [wrap, toggle] = useState(true)
  const marker = useRef<HTMLElement>(null)
  const indexes = useMemo(() => {
    const ranges: number[] = []
    if (query) {
      const pattern = new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'gi')
      for (const result of text.matchAll(pattern)) ranges.push(result.index!)
    }
    return ranges
  }, [text, query])
  const offset = indexes[position]
  useLayoutEffect(() => {
    marker.current?.scrollIntoView({ block: 'center', inline: 'nearest' })
  }, [offset, query, wrap])
  function advance(n: number) {
    if (indexes.length) move((position + n + indexes.length) % indexes.length)
  }
  return (
    <div className="json-view">
      <div className="json-actions">
        <div className="controls">
          {step !== undefined ? (
            <>
              <button className="link" onClick={full}>
                Full trace
              </button>
              <span> / Step {step}</span>
            </>
          ) : (
            <b>{filename}</b>
          )}
        </div>
        <div className="controls">
          <button
            className="trace-action"
            aria-label="Wrap lines"
            title="Wrap lines"
            aria-pressed={wrap}
            onClick={() => toggle(!wrap)}
          >
            <WrapText />
          </button>
          <CopyButton label="JSON" value={text} />
          <button
            className="trace-action"
            aria-label="Download JSON"
            title="Download JSON"
            onClick={() => download(text, filename)}
          >
            <Download />
            <span>Download</span>
          </button>
        </div>
      </div>
      <div
        className="json-find"
        onKeyDown={(e) => {
          if (e.key === 'Enter' && e.target instanceof HTMLInputElement)
            advance(e.shiftKey ? -1 : 1)
        }}
      >
        <Find
          value={query}
          change={(v) => {
            setQuery(v)
            move(0)
          }}
          placeholder="Find in JSON"
        />
        {query && (
          <>
            <small>
              {indexes.length ? position + 1 : 0} / {indexes.length}
            </small>
            <button
              className="icon-btn"
              aria-label="Previous match"
              disabled={!indexes.length}
              onClick={() => advance(-1)}
            >
              <ArrowUp size={16} />
            </button>
            <button
              className="icon-btn"
              aria-label="Next match"
              disabled={!indexes.length}
              onClick={() => advance(1)}
            >
              <ArrowDown size={16} />
            </button>
          </>
        )}
      </div>
      <pre className={wrap ? 'wrapped' : ''} tabIndex={0} aria-label="Trace JSON">
        {offset === undefined ? (
          text
        ) : (
          <>
            {text.slice(0, offset)}
            <mark ref={marker}>{text.slice(offset, offset + query.length)}</mark>
            {text.slice(offset + query.length)}
          </>
        )}
      </pre>
    </div>
  )
}
