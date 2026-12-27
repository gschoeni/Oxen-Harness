import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react'
import {
  ArrowDown,
  ArrowUpRight,
  CheckCircle2,
  ChevronRight,
  CircleAlert,
  Clock3,
  FilePenLine,
  FileSearch,
  FileText,
  LockKeyhole,
  Radio,
  Terminal,
} from 'lucide-react'
import {
  appendEvents,
  emptyChat,
  groupReplies,
  readEvents,
  type LiveCall,
  type ReplyGroup,
  type Turn,
} from './liveStream'
import { suites, title, type Run, type SuiteTask, type SuiteView } from './stats'
import { toolNames } from './trace'
import { MessageText } from './TraceDialog'
import { Payload } from './TraceTools'
import './live.css'

type Connection = 'opening' | 'live' | 'offline' | 'retry' | 'ended' | 'static'

function phaseLabel(connection: Connection, limited: boolean, last?: Turn) {
  if (limited) return 'Preview limit reached · full trace available after grading'
  if (connection === 'static')
    return 'Open Oxen Bench on the machine running the suite to see live messages.'
  if (connection === 'offline') return 'Waiting for a preview from the local runner…'
  if (connection === 'retry') return 'Reconnecting…'
  if (connection === 'ended') return 'Waiting for the grade…'
  if (connection === 'opening') return 'Connecting…'
  if (!last) return 'Preparing workspace…'
  if (!last.status) return last.text ? 'Writing…' : 'Thinking…'
  if (last.status !== 200) return 'Waiting for the runner…'
  return last.calls.length ? 'Running tools…' : 'Waiting for verification…'
}

function usePreview(url: string, active: boolean) {
  const [chat, setChat] = useState(emptyChat)
  const [connection, setConnection] = useState<Connection>('opening')
  useEffect(() => {
    if (!active) return
    const controller = new AbortController()
    const signal = controller.signal
    let timer: number
    async function connect() {
      try {
        const response = await fetch(url, {
          signal,
          mode: 'same-origin',
          cache: 'no-store',
          headers: { 'X-Oxen-Bench': 'live' },
        })
        if (signal.aborted) return
        if (
          response.status === 404 ||
          response.headers.get('content-type')?.includes('text/html')
        ) {
          setConnection('static')
          return
        } else if (response.status === 204) {
          setConnection((old) => (old === 'ended' ? old : 'offline'))
        } else {
          if (!response.ok || !response.body) throw new Error('No stream')
          let next = emptyChat
          await readEvents(response.body, (events) => {
            if (signal.aborted) return
            next = appendEvents(next, events)
            setChat(next)
            setConnection('live')
          })
          if (!signal.aborted) setConnection('ended')
        }
      } catch {
        if (!signal.aborted) setConnection('retry')
      }
      if (!signal.aborted) timer = window.setTimeout(connect, 3000)
    }
    void connect()
    return () => {
      controller.abort()
      window.clearTimeout(timer)
    }
  }, [url, active])
  return { chat, connection }
}

function Clock({ start }: { start: number }) {
  const [now, set] = useState(Date.now)
  useEffect(() => {
    const id = window.setInterval(() => set(Date.now()), 1000)
    return () => window.clearInterval(id)
  }, [])
  const seconds = Math.max(0, Math.floor((now - start) / 1000))
  return (
    <span className="live-clock">
      <Clock3 size={13} />
      {Math.floor(seconds / 60)}m {String(seconds % 60).padStart(2, '0')}s
    </span>
  )
}

const Invocation = memo(function Invocation({ call }: { call: LiveCall }) {
  const [open, set] = useState(false)
  let args = call.args,
    subject = ''
  try {
    const parsed = JSON.parse(args)
    args = JSON.stringify(parsed, null, 2)
    const raw = parsed?.command ?? parsed?.path ?? parsed?.pattern
    if (typeof raw === 'string') subject = raw.split('\n')[0]
  } catch {
    /* A bounded preview can stop in the middle of a JSON value. */
  }
  const Icon =
    call.name === 'run_shell'
      ? Terminal
      : ['write_file', 'edit_file'].includes(call.name)
        ? FilePenLine
        : FileSearch
  const code = call.output?.match(/^exit_code: (\S+)/)?.[1]
  const issue = code ? code !== '0' : call.output?.startsWith('tool error')
  return (
    <details className="live-call" onToggle={(e) => set(e.currentTarget.open)}>
      <summary>
        <Icon size={15} />
        <span>{toolNames[call.name] ?? call.name}</span>
        <code>{subject}</code>
        <small className={issue ? 'negative' : ''}>
          {call.output === undefined
            ? 'Pending'
            : code
              ? 'Exit ' + code
              : issue
                ? 'Error'
                : 'Returned'}
        </small>
        <ChevronRight className="twist" size={14} />
      </summary>
      {open && (
        <div className="call-detail">
          <Payload label="Arguments" value={args || '(none)'} />
          {call.output !== undefined ? (
            <Payload label="Result" value={call.output || '(empty output)'} />
          ) : (
            <p>Waiting for the next model request to report the result.</p>
          )}
        </div>
      )}
    </details>
  )
})

function Reply({ step, text, calls, error }: ReplyGroup) {
  // Pin the visible range while someone is inspecting a result. A new
  // command must not collapse the command they just opened.
  const [pinned, pin] = useState<number>()
  const hidden = Math.min(pinned ?? Infinity, Math.max(0, calls.length - 3))
  return (
    <article
      className="live-reply"
      onClick={(e) => {
        if ((e.target as Element).closest('summary')) pin(hidden)
      }}
    >
      <div className="turn-label">
        <img src="./oxen.svg" alt="" />
        <strong>Oxen</strong>
        <span>Step {step}</span>
      </div>
      {text && <MessageText text={text} />}
      {calls.length > 3 && (
        <button
          className="earlier-calls"
          aria-expanded={!hidden}
          onClick={() => pin(hidden ? 0 : undefined)}
        >
          <ChevronRight size={14} />
          {hidden
            ? 'Show ' + hidden + (hidden === 1 ? ' earlier call' : ' earlier calls')
            : 'Show latest 3 calls'}
        </button>
      )}
      {calls.slice(hidden).map((call, i) => (
        <Invocation call={call} key={hidden + i} />
      ))}
      {error && <small className="negative">Request interrupted · HTTP {error}</small>}
    </article>
  )
}

function Thread({
  report,
  task,
  inspect,
}: {
  report: string
  task: SuiteTask
  inspect: (r: Run) => void
}) {
  const active = task.status === 'In progress'
  const { chat, connection } = usePreview('./__oxen/live/' + report + '/' + task.task, active)
  const box = useRef<HTMLDivElement>(null)
  const [follow, setFollow] = useState(true)
  const last = chat.turns.at(-1)
  const calls = chat.turns.reduce((n, t) => n + t.calls.length, 0)
  const result = task.trials.at(-1)
  const scrollToEnd = () => {
    const el = box.current
    if (el) el.scrollTop = el.scrollHeight
  }
  useLayoutEffect(() => {
    if (follow) scrollToEnd()
  }, [chat, follow, active])
  useLayoutEffect(() => {
    const el = box.current
    if (!follow || !el) return
    const observer = new ResizeObserver(scrollToEnd)
    observer.observe(el)
    return () => observer.disconnect()
  }, [follow])
  return (
    <section className="live-chat" aria-label="Live conversation">
      <div className="live-heading">
        <div>
          <h2>{title(task.task)}</h2>
          <small>
            {suites[task.suite]}
            {chat.attempt > 0 && ' · Attempt ' + chat.attempt} · DeepSeek V4.1 Flash
          </small>
        </div>
        <div className="live-controls">
          {active && !!chat.started && <Clock start={chat.started} />}
          {chat.task && (
            <button
              className="link"
              title="View task"
              aria-label="View task"
              onClick={() => {
                const el = box.current
                if (el && el.scrollHeight > el.clientHeight) {
                  setFollow(false)
                  el.scrollTop = 0
                }
              }}
            >
              <FileText size={15} />
              <span>View task</span>
            </button>
          )}
        </div>
      </div>
      <div
        ref={box}
        className="live-scroll"
        role="region"
        tabIndex={0}
        aria-label="Chat history"
        onScroll={(e) => {
          const el = e.currentTarget
          setFollow(el.scrollHeight - el.clientHeight - el.scrollTop < 32)
        }}
        onClick={(e) => {
          if ((e.target as Element).closest('summary,.task-bubble button,.earlier-calls'))
            setFollow(false)
        }}
      >
        <div className="live-paper">
          {chat.task && (
            <div className="user-turn">
              <b>Benchmark task</b>
              <MessageText text={chat.task} task />
            </div>
          )}
          {groupReplies(chat.turns).map((reply) => (
            <Reply key={reply.step} {...reply} />
          ))}
          {active ? (
            <div className="live-phase" role="status">
              {connection === 'live' && !chat.limited && (
                <span className="live-dots" aria-hidden="true">
                  <i />
                  <i />
                  <i />
                </span>
              )}
              {phaseLabel(connection, chat.limited, last)}
            </div>
          ) : (
            <div className="live-finished" role="status">
              <strong>
                {task.status === 'Ungraded'
                  ? 'Finished without a grade'
                  : result?.score
                    ? 'Trial passed'
                    : 'Trial failed'}
              </strong>
              {result && (
                <button className="link" onClick={() => inspect(result)}>
                  Open full trace <ArrowUpRight size={15} />
                </button>
              )}
            </div>
          )}
        </div>
      </div>
      {!follow && (
        <button
          className="jump-live"
          onClick={() => {
            scrollToEnd()
            setFollow(true)
          }}
        >
          <ArrowDown size={14} />
          Jump to latest
        </button>
      )}
      <div className="live-foot">
        <span>
          <LockKeyhole size={13} />
          Local preview
        </span>
        <span>
          {chat.turns.length.toLocaleString()} {chat.turns.length === 1 ? 'step' : 'steps'} ·{' '}
          {calls.toLocaleString()} {calls === 1 ? 'tool call' : 'tool calls'}
        </span>
      </div>
    </section>
  )
}

export default function Live({
  report,
  view,
  selected,
  inspect,
}: {
  report?: string
  view: SuiteView
  selected?: string
  inspect: (r: Run) => void
}) {
  const running = view.tasks.filter((t) => t.status === 'In progress')
  const first = running[0]?.task
  // Bind an automatic selection to the URL so a new worker cannot replace
  // the conversation while the reader is waiting for its grade.
  useEffect(() => {
    if (!selected && first && report)
      history.replaceState(null, '', '#live/' + report + '/' + first)
  }, [first, report, selected])
  const selectedTask = view.tasks.find((t) => t.task === selected)
  const current =
    selectedTask &&
    (selectedTask.status === 'In progress' ||
      selectedTask.trials.length ||
      selectedTask.status === 'Ungraded')
      ? selectedTask
      : running[0]
  const finished = view.tasks.filter((t) => t.status !== 'In progress' && t.trials.length)
  if (!report || !current)
    return (
      <section className="card live-empty">
        <Radio size={26} />
        <h1>No tasks running</h1>
        <p>When a local suite starts, its conversations will appear here.</p>
        <a href="#results" className="link">
          View results <ArrowUpRight size={15} />
        </a>
      </section>
    )
  const route = (t: SuiteTask) => '#live/' + report + '/' + t.task
  const item = (t: SuiteTask) => {
    const run = t.trials.at(-1)
    const live = t.status === 'In progress'
    const row = (
      <>
        <span className="live-mark">
          {live ? (
            <i />
          ) : run?.score ? (
            <CheckCircle2 size={14} />
          ) : (
            <CircleAlert size={14} className="negative" />
          )}
        </span>
        <span>
          <b>{title(t.task)}</b>
          <small>{suites[t.suite]}</small>
        </span>
      </>
    )
    return live ? (
      <a key={t.task} href={route(t)} aria-current={current === t ? 'true' : undefined}>
        {row}
      </a>
    ) : (
      <button key={t.task} onClick={() => run && inspect(run)}>
        {row}
      </button>
    )
  }
  return (
    <div className="live-shell card">
      <aside className="live-side">
        <div className="live-side-title">
          <h1>Live</h1>
          <span className="badge">{running.length}</span>
        </div>
        <div className="live-list">
          {running.map(item)}
          {!running.length && <p className="muted">No tasks running</p>}
          {!!finished.length && (
            <>
              <h3>Finished</h3>
              {finished.map(item)}
            </>
          )}
        </div>
        <a className="live-progress" href="#results">
          <span>
            {view.count} of {view.planned} graded <ArrowUpRight size={14} />
          </span>
          <progress value={view.count} max={view.planned} />
        </a>
      </aside>
      <div className="live-mobile">
        <label>
          <Radio size={16} />
          Live · {running.length}
        </label>
        <select
          value={route(current)}
          aria-label="Running task"
          onChange={(e) => (location.hash = e.target.value)}
        >
          {!running.includes(current) && (
            <option value={route(current)}>{title(current.task)}</option>
          )}
          {running.map((t) => (
            <option key={t.task} value={route(t)}>
              {title(t.task)}
            </option>
          ))}
        </select>
      </div>
      <Thread task={current} report={report} key={current.task} inspect={inspect} />
    </div>
  )
}
