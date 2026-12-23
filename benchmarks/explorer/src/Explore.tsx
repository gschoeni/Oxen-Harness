import { useState } from 'react'
import {
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  Check,
  ChevronRight,
  FilePenLine,
  Code2,
  FileSearch,
  Terminal,
  Search,
  XCircle,
  FolderGit2,
  Database,
  Braces,
  Route,
  FileClock,
  Regex,
  ArrowRight,
} from 'lucide-react'
import { Identity, Pick, Status } from './ui'
import {
  compact,
  descriptions,
  failed,
  inSuite,
  local,
  localNames,
  mean,
  name,
  peerLink,
  publicNames,
  percent,
  runs,
  snapshot,
  standings,
  suites,
  tasks,
  taskUrl,
  title,
  usd,
  type Run,
  type Suite,
} from './stats'

type Selectors = { inspectTask: (id: string) => void; inspectRun: (r: Run) => void }
const icons: Record<string, typeof Code2> = {
  'httpx-streaming-json-iteration': Route,
  'tomlkit-toml-table-converters': Braces,
  'cancel-async-tasks': Code2,
  'regex-log': Regex,
  'log-summary-date-ranges': FileClock,
  'multi-source-data-merger': Database,
}
function TaskIcon({ id }: { id: string }) {
  const Icon = icons[id] ?? FolderGit2
  return (
    <div className="task-icon">
      <Icon size={20} />
    </div>
  )
}
function SearchBox({
  value,
  change,
  placeholder,
}: {
  value: string
  change: (v: string) => void
  placeholder: string
}) {
  return (
    <label className="search">
      <Search size={16} />
      <input
        aria-label={placeholder}
        type="search"
        value={value}
        placeholder={placeholder}
        onChange={(e) => change(e.target.value)}
      />
    </label>
  )
}
function empty(count: number) {
  return count === 0 && <p className="empty">No matches. Try a different search or filter.</p>
}
function Segments({
  labels,
  choice,
  change,
}: {
  labels: string[]
  choice: number
  change: (v: number) => void
}) {
  return (
    <div className="segments">
      {labels.map((label, i) => (
        <button key={label} aria-pressed={choice === i} onClick={() => change(i)}>
          {label}
        </button>
      ))}
    </div>
  )
}
export function Tasks({ suite, inspectTask }: { suite: Suite } & Pick<Selectors, 'inspectTask'>) {
  const [query, search] = useState('')
  const [source, setSource] = useState(0)
  const [tag, filter] = useState('all')
  const pool = (source ? snapshot.catalog : tasks).filter(
    (t) => inSuite(suite, t) && (source !== 1 || t.light),
  )
  const tags = [...new Set(pool.map((t) => descriptions[t.task]?.[1] ?? t.tag))].sort()
  const list = pool.filter(
    (t) =>
      (tag === 'all' || (descriptions[t.task]?.[1] ?? t.tag) === tag) &&
      [t.task, t.tag, ...(descriptions[t.task] ?? [])]
        .join(' ')
        .toLowerCase()
        .includes(query.toLowerCase()),
  )
  return (
    <>
      <div className="toolbar">
        <Segments
          choice={source}
          labels={['Pilot', 'Light suite', 'Full catalog']}
          change={(v) => {
            setSource(v)
            filter('all')
          }}
        />
        <div className="controls">
          <SearchBox value={query} change={search} placeholder="Search tasks" />
          <Pick
            label="Filter tasks"
            value={tag}
            onChange={filter}
            options={{ all: 'All types', ...Object.fromEntries(tags.map((k) => [k, k])) }}
          />
        </div>
      </div>
      <p className="caption">
        {list.length} {list.length === 1 ? 'task' : 'tasks'} ·{' '}
        {source
          ? 'Pilot tasks include local traces. Other tasks open the public specification.'
          : 'Select a task to review its brief, attempts and traces.'}
      </p>
      <div className="task-list">
        {list.map((t) => {
          const info = descriptions[t.task]
          const group = local.filter((r) => r.id === 'candidate' && r.task === t.task)
          const contents = (
            <>
              <div className="split">
                <TaskIcon id={t.task} />
                {info ? (
                  <span className={'status ' + (group.some((r) => r.score) ? 'pass' : 'fail')}>
                    <i />
                    {group.filter((r) => r.score).length} / {group.length} passed
                  </span>
                ) : (
                  <ArrowUpRight size={17} />
                )}
              </div>
              <h2>{title(t.task)}</h2>
              {info && <p>{info[2]}</p>}
              <div className="task-tags">
                {suites[t.suite]}
                <i />
                {info?.[1] ?? t.tag}
              </div>
            </>
          )
          return info ? (
            <button key={t.task} className="card task-card" onClick={() => inspectTask(t.task)}>
              {contents}
            </button>
          ) : (
            <a
              className="card task-card"
              key={t.task}
              href={taskUrl(t)}
              target="_blank"
              rel="noreferrer"
            >
              {contents}
            </a>
          )
        })}
      </div>
      {empty(list.length)}
    </>
  )
}
type SortKey = 'score' | 'cost' | 'count' | 'label'
export function Board({
  source,
  inspect,
  official,
  setOfficial,
}: {
  source: ReturnType<typeof standings>
  inspect: (id: string) => void
  official: boolean
  setOfficial: (v: boolean) => void
}) {
  const [query, search] = useState('')
  const [sort, setSort] = useState<{ key: SortKey; dir: number }>({ key: 'score', dir: -1 })
  const ranked = source.map((r) => ({ ...r, label: name(r.id) }))
  const shown = ranked
    .filter((r) => r.label.toLowerCase().includes(query.toLowerCase()))
    .sort(
      (a, b) =>
        sort.dir *
        (sort.key === 'label' ? a.label.localeCompare(b.label) : a[sort.key] - b[sort.key]),
    )
  function heading(key: SortKey, text: string) {
    return (
      <button
        onClick={() =>
          setSort({
            key,
            dir: sort.key === key ? -sort.dir : key === 'label' || key === 'cost' ? 1 : -1,
          })
        }
      >
        {text}
        {sort.key === key && (sort.dir > 0 ? <ArrowUp size={13} /> : <ArrowDown size={13} />)}
      </button>
    )
  }
  return (
    <>
      <div className="toolbar">
        <Segments
          choice={+official}
          labels={['Matched pilot', 'Public board']}
          change={(i) => {
            setOfficial(!!i)
            search('')
          }}
        />
        <SearchBox value={query} change={search} placeholder="Search harnesses" />
      </div>
      <div className="card table-card">
        <div className="card-head">
          <h2>{official ? 'Public results' : 'Matched results'}</h2>
          <span className="muted">{source.length} harnesses</span>
        </div>
        <div className="explain">
          {official
            ? 'Full public suite on DeepSeek V4.1 Flash, low effort. Shared ranks reflect statistical ties. Oxen has no official entry.'
            : 'Matched tasks only. Rank uses suite-weighted pass rate, with lower reference cost breaking ties.'}
        </div>
        <div className="board-row head">
          <span>#</span>
          {heading('label', 'Harness')}
          {heading('score', 'Pass rate')}
          {heading('cost', 'Cost / trial')}
          {heading('count', 'Trials')}
          <span />
        </div>
        {shown.map((row) => (
          <button
            key={row.id}
            className={'board-row data-row ' + (row.id === 'candidate' ? 'highlight' : '')}
            onClick={() => inspect(row.id)}
          >
            <span>
              {official ? '=' : ''}
              {row.place}
            </span>
            <Identity id={row.id} />
            <span className="score">
              <i>
                <b style={{ width: row.score * 100 + '%' }} />
              </i>
              {percent(row.score)}
            </span>
            <span>{usd(row.cost)}</span>
            <span>{row.count.toLocaleString()}</span>
            <ChevronRight size={15} />
          </button>
        ))}
        {empty(shown.length)}
      </div>
    </>
  )
}
export function RunList({ items, inspectRun }: { items: Run[] } & Pick<Selectors, 'inspectRun'>) {
  return (
    <div className="run-list">
      {items.map((r) => {
        const trace = snapshot.traces[r.key]
        const body = (
          <>
            <Status run={r} />
            <div className="run-title">
              <strong>{title(r.task)}</strong>
              <small>
                {name(r.id)} · {r.key.split('__').at(-1)} ·{' '}
                {trace
                  ? trace.steps.length + ' tool calls'
                  : snapshot.links[r.key][1] + ' requests'}
              </small>
            </div>
            <div className="run-cost">
              {usd(r.cost)}
              <small>{compact(r.output)} out</small>
            </div>
            {trace ? <ChevronRight size={16} /> : <ArrowUpRight size={16} />}
          </>
        )
        return trace ? (
          <button key={r.key} onClick={() => inspectRun(r)}>
            {body}
          </button>
        ) : (
          <a
            key={r.key}
            href={peerLink(r)}
            target="_blank"
            rel="noreferrer"
            aria-label={'Public trace ' + r.key}
          >
            {body}
          </a>
        )
      })}
      {empty(items.length)}
    </div>
  )
}
const taskOptions = {
  all: 'All tasks',
  ...Object.fromEntries(tasks.map((t) => [t.task, title(t.task)])),
}
export function Traces({ suite, inspectRun }: { suite: Suite } & Pick<Selectors, 'inspectRun'>) {
  const [query, search] = useState('')
  const [archive, switchSource] = useState(0)
  const [status, setStatus] = useState(0)
  const [build, setBuild] = useState('all')
  const [task, setTask] = useState('all')
  const [sort, setSort] = useState('default')
  const source = archive ? runs.filter((r) => snapshot.links[r.key]) : local
  const list = source
    .filter(
      (r) =>
        inSuite(suite, r) &&
        (!status || r.score === status - 1) &&
        (build === 'all' || r.id === build) &&
        (task === 'all' || r.task === task) &&
        [
          title(r.task),
          r.key,
          name(r.id),
          ...(snapshot.traces[r.key]?.steps.map((step) => step[1] + ' ' + step[2]) ?? []),
        ]
          .join(' ')
          .toLowerCase()
          .includes(query.toLowerCase()),
    )
    .sort((a, b) =>
      sort === 'cost'
        ? b.cost - a.cost
        : sort === 'output'
          ? b.output - a.output
          : a.score - b.score || b.cost - a.cost,
    )
  return (
    <>
      <div className="toolbar">
        <Segments
          labels={['Local traces', 'Public archive']}
          choice={archive}
          change={(v) => {
            switchSource(v)
            setBuild('all')
            setStatus(0)
            setTask('all')
            search('')
          }}
        />
        <SearchBox
          value={query}
          change={search}
          placeholder={archive ? 'Task, harness or run ID' : 'Task, tool, file or run ID'}
        />
      </div>
      <div className="card table-card">
        <div className="card-head wrap">
          <h2>
            {archive ? 'Public traces' : 'Local traces'}{' '}
            <span className="badge">{list.length}</span>
          </h2>
          <span className="muted">
            {archive
              ? 'Opens on Hugging Face · Matched tasks'
              : 'Tool activity and verifier results'}
          </span>
        </div>
        <div className="trace-filters">
          <Segments choice={status} change={setStatus} labels={['All', 'Failed', 'Passed']} />
          <Pick
            label={archive ? 'Harness' : 'Build'}
            value={build}
            onChange={setBuild}
            options={
              archive
                ? { all: 'All harnesses', ...publicNames }
                : { all: 'All builds', ...localNames }
            }
          />
          <Pick
            label="Task"
            value={task}
            onChange={setTask}
            options={Object.fromEntries(
              Object.entries(taskOptions).filter(
                ([k]) => k === 'all' || tasks.some((t) => inSuite(suite, t) && t.task === k),
              ),
            )}
          />
          <Pick
            label="Sort traces"
            value={sort}
            onChange={setSort}
            options={{ default: 'Failures first', cost: 'Highest cost', output: 'Most output' }}
          />
        </div>
        <RunList items={list} inspectRun={inspectRun} />
      </div>
    </>
  )
}
const tools: Record<string, string> = {
  run_shell: 'Run shell',
  read_file: 'Read file',
  write_file: 'Write file',
  edit_file: 'Edit file',
  find_files: 'Find files',
  search_files: 'Search files',
  task_output: 'Task output',
  kill_task: 'Stop task',
}
export function Trace({ run }: { run: Run }) {
  const trace = snapshot.traces[run.key]
  const [query, search] = useState('')
  const [filter, setFilter] = useState(0)
  const [cursor, setCursor] = useState(0)
  const [focal, focus] = useState<number>()
  const steps = trace.steps
    .map((step, index) => ({ step, index }))
    .filter(
      ({ step }) =>
        (!filter ||
          (filter === 1 ? failed(step) : ['write_file', 'edit_file'].includes(step[1]))) &&
        [tools[step[1]], ...step].join(' ').toLowerCase().includes(query.toLowerCase()),
    )
  const checks = trace.checks
  return (
    <>
      <div className="split">
        <Status run={run} />
        <small className="mono">{run.key.split('__').at(-1)}</small>
      </div>
      <h3>{title(run.task)}</h3>
      <p className="muted">
        {name(run.id)} · {suites[run.suite as Suite]} · {trace.rounds} agent steps
      </p>
      <div className="facts">
        <span>
          Cost<strong>{usd(run.cost)}</strong>
        </span>
        <span>
          Input<strong>{compact(run.input)}</strong>
        </span>
        <span>
          Cached<strong>{percent(run.cached / run.input)}</strong>
        </span>
        <span>
          Output<strong>{compact(run.output)}</strong>
        </span>
      </div>
      <div className="verdict">
        <strong>Verifier</strong>
        <p>
          {checks[0] !== null
            ? `${checks[0]}/${checks[1]} new checks and ${checks[2]}/${checks[3]} existing checks passed.`
            : run.score
              ? 'All required checks passed.'
              : run.task === 'cancel-async-tasks'
                ? 'The cancellation test missed cleanup when tasks were interrupted.'
                : 'The verifier reported a failure.'}
          {trace.interrupted
            ? ' The run stopped after repeated rate limits.'
            : run.task.startsWith('httpx') && !run.score
              ? ' Invalid JSON left a response open during asynchronous iteration.'
              : ''}
        </p>
      </div>
      <h3 className="activity-title">
        Tool activity <span className="badge">{trace.steps.length}</span>
      </h3>
      <div className="timeline" role="toolbar" aria-label="Tool activity overview">
        {trace.steps.map((s, i) => (
          <button
            key={i}
            className={
              failed(s) ? 'error' : s[1].includes('edit') || s[1].includes('write') ? 'edit' : ''
            }
            title={`${i + 1}. ${tools[s[1]]} · ${s[3]}`}
            aria-label={`Go to tool call ${i + 1}`}
            tabIndex={i === cursor ? 0 : -1}
            onFocus={() => setCursor(i)}
            onKeyDown={(event) => {
              const next: Record<string, number> = {
                ArrowLeft: i - 1,
                ArrowRight: i + 1,
                Home: 0,
                End: trace.steps.length - 1,
              }
              if (!(event.key in next)) return
              event.preventDefault()
              const target = event.currentTarget.parentElement?.children[next[event.key]]
              if (target instanceof HTMLButtonElement) target.focus()
            }}
            onClick={() => {
              search('')
              setFilter(0)
              focus(i)
              requestAnimationFrame(() =>
                document.getElementById('call-' + i)?.scrollIntoView({ block: 'center' }),
              )
            }}
          />
        ))}
      </div>
      <div className="toolbar">
        <Segments labels={['All', 'Issues', 'Edits']} choice={filter} change={setFilter} />
        <SearchBox value={query} change={search} placeholder="Find a step" />
      </div>
      <p className="caption">
        Recorded calls in order. Commands and output are summarized for privacy. Nonzero exits can
        be intentional.
      </p>
      <div className="calls">
        {steps.map(({ step: s, index: i }) => {
          const Icon =
            s[1] === 'run_shell'
              ? Terminal
              : s[1] === 'edit_file' || s[1] === 'write_file'
                ? FilePenLine
                : FileSearch
          return (
            <details id={'call-' + i} key={i} className={focal === i ? 'focal' : ''}>
              <summary onClick={() => focus(i)}>
                <span>{i + 1}</span>
                <Icon size={16} />
                <span>
                  {tools[s[1]] ?? 'Other tool'} <code>{s[2]}</code>
                </span>
                <small className={failed(s) ? 'negative' : ''}>
                  {failed(s) ? <XCircle size={13} /> : <Check size={13} />}
                  {s[3]}
                </small>
              </summary>
              <p>
                ATIF step {s[0]} · {s[1]} · {s[4].toLocaleString()} bytes returned
              </p>
            </details>
          )
        })}
        {empty(steps.length)}
      </div>
    </>
  )
}

export function TaskDetail({
  id,
  inspectRun,
  initial = 'candidate',
  peer,
}: { id: string; initial?: string; peer?: string } & Pick<Selectors, 'inspectRun'>) {
  const task = tasks.find((t) => t.task === id)!
  const [h, select] = useState(initial)
  const group = runs.filter((r) => r.task === id)
  const subset = group.filter((r) => r.id === h)
  return (
    <>
      <div className="split">
        <TaskIcon id={id} />
        <a className="link" target="_blank" rel="noreferrer" href={taskUrl(task)}>
          Original task <ArrowUpRight size={14} />
        </a>
      </div>
      <h3>{title(id)}</h3>
      <p className="muted">
        {suites[task.suite]} · {descriptions[id][1]}
      </p>
      <p>{descriptions[id][2]}</p>
      {peer && (
        <div className="compare-detail">
          <div>
            <span>Harness</span>
            <span>Passed</span>
            <span>Cost</span>
            <span>Output</span>
          </div>
          {['candidate', peer].map((k) => {
            const attempts = group.filter((r) => r.id === k)
            return (
              <button key={k} aria-pressed={k === h} onClick={() => select(k)}>
                <Identity id={k} />
                <span>
                  {attempts.filter((r) => r.score).length}/{attempts.length}
                </span>
                <span>{usd(mean(attempts.map((r) => r.cost)))}</span>
                <span>{compact(Math.round(mean(attempts.map((r) => r.output))))}</span>
              </button>
            )
          })}
        </div>
      )}
      <div className="split wrap">
        <h3>Trials</h3>
        <Pick
          label="Harness"
          value={h}
          onChange={select}
          options={Object.fromEntries(
            [...new Set(group.map((r) => r.id))]
              .sort(
                (a, b) =>
                  Number(!localNames[a]) - Number(!localNames[b]) || name(a).localeCompare(name(b)),
              )
              .map((k) => [k, name(k)]),
          )}
        />
      </div>
      <p className="muted">
        {subset.filter((r) => r.score).length} of {subset.length} passed ·{' '}
        {usd(mean(subset.map((r) => r.cost)))} average reference cost
      </p>
      <RunList items={subset} inspectRun={inspectRun} />
      {!localNames[h] && (
        <p className="caption">
          Public traces open in the Hugging Face trajectory archive as structured text.
        </p>
      )}
    </>
  )
}
export function Harness({
  id,
  official,
  suite,
  openTask,
}: {
  id: string
  official: boolean
  suite: Suite
  openTask: (id: string) => void
}) {
  const info = snapshot.info[id]
  return (
    <>
      <div className="split">
        <Identity id={id} />
        <small className="mono">{info?.version ?? 'Local pilot'}</small>
      </div>
      {official ? (
        <>
          <h3>Public board · DeepSeek V4.1 Flash</h3>
          <div className="facts">
            <span>
              Pass rate<strong>{percent(info.score)}</strong>
            </span>
            <span>
              Cost / trial<strong>{usd(info.cost)}</strong>
            </span>
            <span>
              Trials<strong>{info.count}</strong>
            </span>
            <span>
              Calls / trial<strong>{info.calls.toFixed(1)}</strong>
            </span>
          </div>
          <p>
            Full-suite results include {info.passes} passing trials and {compact(info.tokens)}{' '}
            tokens per trial on average.
          </p>
          <a
            className="link"
            href="https://huggingface.co/spaces/harness-hub/harness-leaderboard"
            target="_blank"
            rel="noreferrer"
          >
            Open public board <ArrowUpRight size={15} />
          </a>
        </>
      ) : (
        <>
          <p className="muted">Matched pilot · {suites[suite]}</p>
          <h3>Task results</h3>
          {tasks
            .filter((t) => inSuite(suite, t))
            .map(({ task }) => {
              const group = runs.filter((r) => r.task === task && r.id === id)
              return (
                <button className="task-link" key={task} onClick={() => openTask(task)}>
                  {title(task)}
                  <span>
                    {group.filter((r) => r.score).length}/{group.length} passed
                  </span>
                  <ArrowRight size={15} />
                </button>
              )
            })}
        </>
      )}
    </>
  )
}
