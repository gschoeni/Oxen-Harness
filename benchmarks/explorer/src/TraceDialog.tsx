import { memo, useEffect, useMemo, useRef, useState } from 'react'
import Markdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import {
  ArrowDown,
  ArrowLeft,
  Braces,
  ChevronRight,
  ChevronDown,
  CircleAlert,
  CircleCheck,
  FileUp,
  Info,
  LockKeyhole,
  Maximize2,
  MessageSquare,
  Minimize2,
  Settings2,
  Terminal,
  X,
} from 'lucide-react'
import { Dialog, Status } from './ui'
import {
  compact,
  descriptions,
  name,
  percent,
  snapshot,
  suites,
  title,
  usd,
  type Run,
  type Suite,
} from './stats'
import { buildTrace, parseRecording, activity, type Call, type Recording } from './trace'
import { CallList, JsonView, Timeline, ToolExplorer, type InspectStep } from './TraceTools'
import './trace.css'

type Trial = ReturnType<typeof buildTrace>
type Destination =
  | { tab: 'Conversation' }
  | { tab: 'Tool calls'; start?: number | 'Issues' | 'Edits' }
  | { tab: 'JSON'; step?: number }

function useRecording(run: Run) {
  const [recording, setRecording] = useState<Recording>()
  const [loading, setLoading] = useState(true)
  const [error, warn] = useState('')
  useEffect(() => {
    const controller = new AbortController()
    async function load() {
      try {
        if (!['localhost', '127.0.0.1'].includes(location.hostname)) return
        const response = await fetch('/__oxen/trace/' + encodeURIComponent(run.key), {
          signal: controller.signal,
          mode: 'same-origin',
          cache: 'no-store',
          headers: { 'X-Oxen-Bench': 'trace' },
        })
        if (response.status === 204 || response.status === 404) return
        if (!response.ok)
          throw new Error('Cannot access the local recording. Check the configured jobs folder.')
        if (!response.headers.get('content-type')?.startsWith('application/json')) return
        const value = parseRecording(await response.text(), run)
        if (!controller.signal.aborted) setRecording(value)
      } catch (e) {
        if (!controller.signal.aborted)
          warn(e instanceof Error ? e.message : 'Could not load recording.')
      } finally {
        if (!controller.signal.aborted) setLoading(false)
      }
    }
    load()
    return () => controller.abort()
  }, [run])
  async function open(file: File) {
    try {
      if (file.size > 16 * 1024 * 1024) throw new Error('Choose a trajectory.json under 16 MB.')
      setRecording(parseRecording(await file.text(), run))
      warn('')
    } catch (e) {
      warn(e instanceof Error ? e.message : 'Could not read recording.')
    }
  }
  return { loading, error, recording, open }
}

function Verdict({ run }: { run: Run }) {
  const { checks, interrupted } = snapshot.traces[run.key]
  const Icon = run.score ? CircleCheck : CircleAlert
  return (
    <section className="verdict">
      <strong>
        <Icon size={16} className={run.score ? 'positive' : 'negative'} />
        Verifier
      </strong>
      <p>
        {checks[0] !== null
          ? checks[0] +
            '/' +
            checks[1] +
            ' new checks and ' +
            checks[2] +
            '/' +
            checks[3] +
            ' existing checks passed.'
          : run.score
            ? 'All required checks passed.'
            : run.task === 'cancel-async-tasks'
              ? 'The cancellation test missed cleanup when tasks were interrupted.'
              : 'The verifier reported a failure.'}
      </p>
      {interrupted ? (
        <p>The run stopped after repeated rate limits.</p>
      ) : (
        run.task.startsWith('httpx') &&
        !run.score && <p>Invalid JSON left a response open during asynchronous iteration.</p>
      )}
    </section>
  )
}

function RunInfo({
  run,
  calls,
  showActivity,
  go,
}: {
  run: Run
  calls: Call[]
  showActivity: boolean
  go: (d: Destination) => void
}) {
  return (
    <>
      <Verdict run={run} />
      <section className="run-stats">
        <strong>Run details</strong>
        <dl>
          {[
            ['Cost per trial', usd(run.cost)],
            ['Input tokens', compact(run.input)],
            ['Cached input', percent(run.cached / run.input)],
            ['Output tokens', compact(run.output)],
            ['Agent steps', snapshot.traces[run.key].rounds],
          ].map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd>{v}</dd>
            </div>
          ))}
        </dl>
      </section>
      {showActivity && (
        <section className="activity">
          <strong>
            Tool activity <span className="badge">{calls.length}</span>
          </strong>
          <Timeline calls={calls} jump={(n) => go({ tab: 'Tool calls', start: n })} />
          <div className="controls">
            {(['Issues', 'Edits'] as const).map((key) => (
              <button key={key} onClick={() => go({ tab: 'Tool calls', start: key })}>
                <i />
                {calls.filter((c) => (key === 'Issues' ? c.issue : c.edit)).length}{' '}
                {key.toLowerCase()} <ChevronRight size={12} />
              </button>
            ))}
          </div>
        </section>
      )}
    </>
  )
}

// Treat all messages as untrusted text. Even Markdown images must never
// contact a remote host while the user is reviewing a private trace.
const MessageText = memo(function MessageText({
  text,
  task = false,
}: {
  text: string
  task?: boolean
}) {
  const [expanded, set] = useState(false)
  const long = task && (text.length > 440 || text.split('\n').length > 5)
  return (
    <div className={task ? 'task-bubble' : 'assistant-message'}>
      <div className={'prose ' + (long && !expanded ? 'truncated' : '')}>
        <Markdown
          remarkPlugins={[remarkGfm]}
          skipHtml
          components={{
            a: ({ children }) => <span>{children}</span>,
            img: ({ alt }) => <span>{alt}</span>,
          }}
        >
          {text}
        </Markdown>
      </div>
      {long && (
        <button aria-expanded={expanded} className="link" onClick={() => set(!expanded)}>
          {expanded ? 'Show less' : 'Read full task'}
          <ChevronDown size={14} />
        </button>
      )}
    </div>
  )
})

function CallGroup({ calls, inspect }: { calls: Call[]; inspect: InspectStep }) {
  const [expanded, toggle] = useState(false)
  const issues = calls.filter((c) => c.issue).length
  return (
    <details className="call-group" onToggle={(e) => toggle(e.currentTarget.open)}>
      <summary>
        <ChevronRight size={15} className="twist" />
        <span>{activity(calls)}</span>
        {issues > 0 && (
          <small className="issue-count">
            <CircleAlert size={13} />
            {issues} {issues === 1 ? 'issue' : 'issues'}
          </small>
        )}
      </summary>
      {expanded && <CallList calls={calls} inspect={inspect} />}
    </details>
  )
}

function Conversation({
  run,
  messages,
  complete,
  inspect,
}: {
  run: Run
  messages: Trial['messages']
  complete: boolean
  inspect: InspectStep
}) {
  const last = messages.at(-1)
  const hasReply = complete && last?.role === 'agent' && last.text.trim() && !last.calls.length
  const end = useRef<HTMLElement>(null)
  const jump = () => end.current?.scrollIntoView({ block: 'start' })
  return (
    <div className="conversation">
      {complete ? (
        <div className="chat-start">
          {messages[0]?.role === 'system' && (
            <details>
              <summary>
                <Settings2 size={14} />
                System instructions
                <ChevronRight className="twist" size={13} />
              </summary>
              <pre>{messages[0].text}</pre>
            </details>
          )}
          <button className="link" onClick={jump}>
            {hasReply ? 'Final reply' : 'Last step'} <ArrowDown size={14} />
          </button>
        </div>
      ) : (
        <>
          <div className="user-turn">
            <b>Task brief</b>
            <MessageText task text={descriptions[run.task][2]} />
          </div>
          <div className="turn-label">
            <img src="./oxen.svg" alt="" />
            <strong>Recorded activity</strong>
          </div>
          <p className="muted">
            This summary groups calls by agent step. Open the recording for verbatim messages and
            results.
          </p>
        </>
      )}
      {messages.map((m, i) => {
        if (!i && m.role === 'system') return null
        if (m.role === 'user')
          return (
            <div className="user-turn" key={i}>
              <b>Benchmark task</b>
              <MessageText task text={m.text} />
            </div>
          )
        if (m.role !== 'agent')
          return (
            <details className="background-result" key={i}>
              <summary>
                {m.role === 'background' ? 'Background task result' : 'System instructions'}
              </summary>
              <pre>{m.text}</pre>
            </details>
          )
        const lastStep = m.calls.at(-1)?.step ?? m.step
        return (
          <article
            ref={last === m ? end : undefined}
            key={i}
            className={'agent-turn ' + (!complete ? 'condensed' : '')}
          >
            {complete ? (
              <div className="turn-label">
                <img src="./oxen.svg" alt="" />
                <strong>Oxen</strong>
                <span>
                  {last === m && hasReply ? 'Final reply · ' : ''}
                  {lastStep === m.step ? 'Step ' + m.step : 'Steps ' + m.step + '–' + lastStep}
                </span>
                <button
                  className="trace-action"
                  title="View step JSON"
                  aria-label={'View step ' + m.step + ' JSON'}
                  onClick={() => inspect(m.step)}
                >
                  <Braces />
                </button>
              </div>
            ) : (
              <span>Step {m.step}</span>
            )}
            {m.text && <MessageText text={m.text} />}
            {!!m.calls.length && <CallGroup calls={m.calls} inspect={inspect} />}
          </article>
        )
      })}
      {complete && !hasReply && <p className="muted">The recording ends without a final reply.</p>}
    </div>
  )
}

export default function TraceDialog({
  run,
  close,
  back,
}: {
  run: Run
  close: () => void
  back?: () => void
}) {
  const [destination, setTab] = useState<Destination>({ tab: 'Conversation' })
  const [fullSize, resize] = useState(false)
  const [info, details] = useState(false)
  const { recording, loading, error, open } = useRecording(run)
  const summary = snapshot.traces[run.key]
  const { calls, messages } = useMemo(
    () => buildTrace(summary.steps, recording),
    [summary, recording],
  )
  const input = useRef<HTMLInputElement>(null)
  const go = (d: Destination) => {
    details(false)
    setTab(d)
  }
  const inspect = (step: number) => go({ tab: 'JSON', step })
  const step = destination.tab === 'JSON' ? destination.step : undefined
  const json = useMemo(() => {
    if (step !== undefined)
      return (
        recording?.steps.find((s) => s.step_id === step) ?? {
          step,
          calls: calls.filter((c) => c.step === step),
        }
      )
    return (
      recording ?? {
        source: 'Oxen Bench summary',
        trial: run,
        checks: summary.checks,
        interrupted: summary.interrupted,
        calls,
      }
    )
  }, [step, recording, summary, run, calls])
  const heading = (
    <>
      {back && (
        <button className="icon-btn" aria-label="Back" onClick={back}>
          <ArrowLeft />
        </button>
      )}
      <div className="trace-title">
        <div>
          <h2>{title(run.task)}</h2>
          <Status run={run} />
        </div>
        <small>
          {name(run.id)} · {suites[run.suite as Suite]} · <code>{run.key.split('__').at(-1)}</code>
        </small>
      </div>
      <button
        className="icon-btn info-toggle"
        aria-label="Run details"
        aria-pressed={info}
        onClick={() => details(!info)}
      >
        <Info />
      </button>
      <button
        className="icon-btn expand-trace"
        aria-label={fullSize ? 'Restore trace size' : 'Expand trace'}
        onClick={() => resize(!fullSize)}
      >
        {fullSize ? <Minimize2 /> : <Maximize2 />}
      </button>
    </>
  )
  return (
    <Dialog title="Trial trace" heading={heading} close={close}>
      <div className={'trace-view' + (fullSize ? ' enlarged' : '') + (info ? ' show-info' : '')}>
        <div className="trace-main">
          <div className="trace-tabs">
            {(['Conversation', 'Tool calls', 'JSON'] as const).map((tab) => {
              const Icon =
                tab === 'Conversation' ? MessageSquare : tab === 'JSON' ? Braces : Terminal
              return (
                <button
                  key={tab}
                  aria-label={tab}
                  aria-pressed={destination.tab === tab}
                  onClick={() => go({ tab })}
                >
                  <Icon size={16} />
                  {tab}
                  {tab === 'Tool calls' && <span className="badge">{calls.length}</span>}
                </button>
              )
            })}
          </div>
          {loading ? (
            <p className="trace-loading">Opening recording…</p>
          ) : (
            <>
              {!recording && (
                <div className="summary-notice">
                  <span>Summary only</span>
                  <input
                    hidden
                    type="file"
                    accept=".json,application/json"
                    ref={input}
                    onChange={(e) => {
                      const file = e.currentTarget.files?.[0]
                      if (file) void open(file)
                      e.currentTarget.value = ''
                    }}
                  />
                  <button className="link" onClick={() => input.current?.click()}>
                    <FileUp size={14} />
                    Open recording
                  </button>
                  {error && <p role="alert">{error}</p>}
                </div>
              )}
              <div className="trace-pane" hidden={destination.tab !== 'Conversation'}>
                <Conversation
                  run={run}
                  messages={messages}
                  complete={!!recording}
                  inspect={inspect}
                />
              </div>
              {destination.tab !== 'Conversation' && (
                <ToolExplorer
                  calls={calls}
                  inspect={inspect}
                  hidden={destination.tab === 'JSON'}
                  start={destination.tab === 'Tool calls' ? destination.start : undefined}
                />
              )}
              {destination.tab === 'JSON' && (
                <JsonView
                  key={step ?? 'all'}
                  step={step}
                  value={json}
                  full={() => go({ tab: 'JSON' })}
                  filename={
                    (recording ? 'trajectory' : 'summary') +
                    '-' +
                    run.key.split('__').at(-1) +
                    (step === undefined ? '' : '-step-' + step) +
                    '.json'
                  }
                />
              )}
            </>
          )}
        </div>
        <aside className="trace-info">
          <div className="mobile-details">
            <h3>Run details</h3>
            <button className="icon-btn" aria-label="Hide details" onClick={() => details(false)}>
              <X size={16} />
            </button>
          </div>
          <RunInfo
            run={run}
            calls={calls}
            showActivity={destination.tab === 'Conversation'}
            go={go}
          />
          <div className="trace-source">
            <LockKeyhole size={14} />
            {recording ? 'Local ATIF recording' : 'Local snapshot'}
          </div>
        </aside>
      </div>
    </Dialog>
  )
}
