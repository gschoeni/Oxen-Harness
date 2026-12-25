import { useState } from 'react'
import {
  ArrowDown,
  ArrowUp,
  ArrowUpRight,
  ChevronRight,
  Code2,
  Search,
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
  harnessName,
  peerTask,
  type SuiteView,
  type SuiteTask,
  descriptions,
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
  type Build,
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
export function SearchBox({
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
export function Segments({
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
export function Tasks({
  suite,
  build,
  inspectTask,
  view,
}: { suite: Suite; build: Build; view?: SuiteView } & Pick<Selectors, 'inspectTask'>) {
  const [query, search] = useState('')
  const [source, setSource] = useState(0)
  const [tag, filter] = useState('all')
  const results = new Map(view?.tasks.map((t) => [t.task, t]))
  const current = view?.tasks.filter((t) => t.status !== 'Excluded')
  const pool = (source ? snapshot.catalog : (current ?? tasks)).filter(
    (t) => inSuite(suite, t) && (source !== 1 || t.light),
  )
  const tags = [...new Set(pool.map((t) => descriptions[t.task]?.[1] ?? t.tag))].sort()
  const list = pool.filter(
    (t) =>
      (tag === 'all' || (descriptions[t.task]?.[1] ?? t.tag) === tag) &&
      [title(t.task), t.task, t.tag, ...(descriptions[t.task] ?? [])]
        .join(' ')
        .toLowerCase()
        .includes(query.toLowerCase()),
  )
  return (
    <>
      <div className="toolbar">
        <Segments
          choice={source}
          labels={[view ? 'Evaluation' : 'Pilot', 'Light suite', 'Full catalog']}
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
        {view
          ? 'Open a graded task to inspect its attempts and traces.'
          : source
            ? 'Pilot tasks include local traces. Other tasks open the public specification.'
            : 'Select a task to review its brief, attempts and traces.'}
      </p>
      <div className="task-list">
        {list.map((t) => {
          const info = descriptions[t.task]
          const result = results.get(t.task)
          const group = result?.trials ?? local.filter((r) => r.id === build && r.task === t.task)
          const inspectable = view ? group.length > 0 : !!info
          const contents = (
            <>
              <div className="split">
                <TaskIcon id={t.task} />
                {inspectable ? (
                  <span className={'status ' + (group.some((r) => r.score) ? 'pass' : 'fail')}>
                    <i />
                    {group.filter((r) => r.score).length} / {group.length} passed
                  </span>
                ) : result ? (
                  <span className="task-state" data-state={result.status}>
                    {result.status}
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
          if (result?.status === 'Excluded')
            return (
              <article key={t.task} className="card task-card">
                {contents}
              </article>
            )
          return inspectable ? (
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
  graded,
}: {
  graded?: number
  source: ReturnType<typeof standings>
  inspect: (id: string) => void
  official: boolean
  setOfficial: (v: boolean) => void
}) {
  const [query, search] = useState('')
  const [sort, setSort] = useState<{ key: SortKey; dir: number }>({ key: 'score', dir: -1 })
  const ranked = source.map((r) => ({ ...r, label: harnessName(r.id) }))
  const shown = ranked
    .filter((r) => r.label.toLowerCase().includes(query.toLowerCase()))
    .sort((a, b) => {
      const key = sort.key
      if (key === 'cost' && (a.cost === null || b.cost === null))
        return Number(a.cost === null) - Number(b.cost === null)
      return (
        sort.dir *
        (key === 'label' ? a.label.localeCompare(b.label) : (a[key] ?? 0) - (b[key] ?? 0))
      )
    })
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
          labels={[graded !== undefined ? 'Matched tasks' : 'Matched pilot', 'Public board']}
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
            : graded !== undefined
              ? `Based on ${graded} graded tasks. Each public harness has three attempts per task. Incomplete costs are shown as a dash. Rankings are provisional.`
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
            className={'board-row data-row ' + (localNames[row.id] ? 'highlight' : '')}
            onClick={() => inspect(row.id)}
          >
            <span>
              {official ? '=' : ''}
              {row.place}
            </span>
            <Identity id={row.id} label={row.label} />
            <span className="score">
              <i>
                <b style={{ width: row.score * 100 + '%' }} />
              </i>
              {percent(row.score)}
            </span>
            <span>{row.cost === null ? '—' : usd(row.cost)}</span>
            <span>{row.count.toLocaleString()}</span>
            <ChevronRight size={15} />
          </button>
        ))}
        {!official && graded === 0 ? (
          <p className="empty">Waiting for the first grade.</p>
        ) : (
          empty(shown.length)
        )}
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
              {r.cost === null ? (
                <small>Usage unavailable</small>
              ) : (
                <>
                  {usd(r.cost)}
                  <small>{compact(r.output)} out</small>
                </>
              )}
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
  ...Object.fromEntries(snapshot.catalog.map((t) => [t.task, title(t.task)])),
}
export function Traces({
  suite,
  inspectRun,
  selection,
}: {
  suite: Suite
  selection?: { build: Build; options: Record<string, string>; setBuild: (id: Build) => void }
} & Pick<Selectors, 'inspectRun'>) {
  const [query, search] = useState('')
  const [archive, switchSource] = useState(0)
  const [status, setStatus] = useState(0)
  const [override, setOverride] = useState<string>()
  const build = override ?? (archive ? 'all' : (selection?.build ?? 'all'))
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
          r.task,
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
        ? (b.cost ?? -1) - (a.cost ?? -1)
        : sort === 'output'
          ? (b.output ?? -1) - (a.output ?? -1)
          : a.score - b.score || (b.cost ?? -1) - (a.cost ?? -1),
    )
  return (
    <>
      <div className="toolbar">
        <Segments
          labels={['Local traces', 'Public archive']}
          choice={archive}
          change={(v) => {
            switchSource(v)
            setOverride(undefined)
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
            onChange={(id) => {
              if (!archive && selection && id in selection.options) {
                selection.setBuild(id)
                setOverride(undefined)
              } else setOverride(id)
            }}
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
                ([k]) => k === 'all' || source.some((t) => inSuite(suite, t) && t.task === k),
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
export function TaskDetail({
  id,
  inspectRun,
  initial,
  peer,
}: { id: string; initial: string; peer?: string } & Pick<Selectors, 'inspectRun'>) {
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
          {[initial, peer].map((k) => {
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
  view,
}: {
  view?: SuiteView
  id: string
  official: boolean
  suite: Suite
  openTask: (id: string) => void
}) {
  const info = snapshot.info[id]
  return (
    <>
      <div className="split">
        <Identity id={id} label={harnessName(id)} />
        <small className="mono">
          {info?.version ?? (view ? 'Local evaluation' : 'Local pilot')}
        </small>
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
      ) : view ? (
        <>
          <p className="muted">
            {view.graded} matched tasks · {suites[suite]}
          </p>
          <h3>Task results</h3>
          {view.scored.map((t) => {
            const { passes, count } = id === view.id ? t.metrics : peerTask(id, t.index)
            return (
              <button className="task-link" key={t.task} onClick={() => openTask(t.task)}>
                {title(t.task)}{' '}
                <span>
                  {passes}/{count} passed
                </span>
                <ArrowRight size={15} />
              </button>
            )
          })}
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

export function SuiteTaskDetail({
  task,
  peer,
  inspectRun,
}: { task: SuiteTask; peer?: string } & Pick<Selectors, 'inspectRun'>) {
  const comparison = [{ id: task.trials[0].id, ...task.metrics }]
  if (peer && snapshot.cells[peer]) comparison.push({ id: peer, ...peerTask(peer, task.index) })
  return (
    <>
      <div className="split">
        <TaskIcon id={task.task} />
        <a className="link" target="_blank" rel="noreferrer" href={taskUrl(task)}>
          Original task <ArrowUpRight size={14} />
        </a>
      </div>
      <h3>{title(task.task)}</h3>
      <p className="muted">
        {suites[task.suite]} · {descriptions[task.task]?.[1] ?? task.tag}
      </p>
      {descriptions[task.task] && <p>{descriptions[task.task][2]}</p>}
      <div className="compare-detail">
        <div>
          <span>Harness</span>
          <span>Passed</span>
          <span>Cost</span>
          <span>Output</span>
        </div>
        {comparison.map((r) => (
          <div key={r.id}>
            <Identity id={r.id} label={harnessName(r.id)} />
            <span>
              {r.passes}/{r.count}
            </span>
            <span>{r.cost === null ? '—' : usd(r.cost)}</span>
            <span>{r.output === null ? '—' : compact(Math.round(r.output))}</span>
          </div>
        ))}
      </div>
      <h3>Oxen trials</h3>
      <RunList items={task.trials} inspectRun={inspectRun} />
    </>
  )
}
