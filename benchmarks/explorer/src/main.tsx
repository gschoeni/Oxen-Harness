import { lazy, Suspense, useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import {
  Activity,
  ArrowLeft,
  ArrowUpRight,
  BookOpen,
  CalendarDays,
  ChartNoAxesColumn,
  CheckCircle2,
  Coins,
  Cpu,
  Download,
  Layers3,
  LayoutGrid,
  ListChecks,
  Target,
  Trophy,
} from 'lucide-react'
import '@fontsource-variable/inter'
import { Breakdown, Distribution, Leaders, Pareto } from './Charts'
import { Board, Harness, RunList, TaskDetail, Tasks, Traces } from './Explore'
import { Terrain } from './Terrain'
import { Delta, Dialog, Pick } from './ui'
import {
  compact,
  inSuite,
  local,
  name,
  title,
  percent,
  rank,
  standings,
  snapshot,
  suites,
  summary,
  usd,
  type Run,
  type Suite,
} from './stats'
import './brand.css'
import './style.css'

const TraceDialog = lazy(() => import('./TraceDialog'))

const pages = [
  { key: 'overview', label: 'Overview', title: 'Benchmark overview', icon: LayoutGrid },
  { key: 'tasks', label: 'Tasks', title: 'Task library', icon: ListChecks },
  { key: 'traces', label: 'Traces', title: 'Trace explorer', icon: Activity },
  { key: 'leaderboard', label: 'Leaderboard', title: 'Leaderboard', icon: Trophy },
]
const current = () => pages.find((p) => location.hash.split('/')[0] === '#' + p.key) ?? pages[0]
type Detail =
  | { kind: 'Methodology' }
  | { kind: 'Oxen vs baseline' }
  | { kind: 'Harness results'; id: string }
  | { kind: 'Task details'; id: string; initial?: string; peer?: string }
  | { kind: 'Trial trace'; run: Run }
  | { kind: 'Selected trials'; items: Run[] }

function linkedTrial(): Detail[] {
  const run = local.find((r) => location.hash === '#traces/' + r.key)
  return run ? [{ kind: 'Trial trace', run }] : []
}

function Method() {
  return (
    <>
      <h3>Matched pilot</h3>
      <p>
        Oxen and 25 public harnesses attempted the same six tasks on DeepSeek V4.1 Flash at low
        effort. This small local comparison is exploratory. Oxen has no official score.
      </p>
      <p>
        We average graded trials for each task, then average tasks within each suite and give the
        two suites equal weight. For example, Oxen passed 13 of 14 trials, but one of the two
        DeepSWE tasks failed. That gives 50% on DeepSWE and 100% on Terminal-Bench, or 75% overall.
      </p>
      <h3>Costs and changes</h3>
      <p>
        Reference costs per million tokens are $0.13 for new input, $0.002 for cached input and
        $0.59 for output. Changes compare Oxen with its earlier baseline on the selected suites.
        Pass rate changes use percentage points (pp). A task counts as solved if any trial passed.
      </p>
      <h3>Sources</h3>
      <p>
        The public board uses full-suite scores and costs from the published snapshot. The public
        board assigns shared ranks when the bootstrap interval for the score difference includes
        zero. Matched results use up to three graded attempts per task from the trajectory archive.
        The snapshot contains redacted tool activity. Open an original recording locally to see the
        full conversation, inputs and results.
      </p>
      <a
        className="link"
        href="https://huggingface.co/spaces/harness-hub/harness-leaderboard"
        target="_blank"
        rel="noreferrer"
      >
        Harness Leaderboard v{snapshot.version} <ArrowUpRight size={14} />
      </a>
      <p>
        <a
          className="link"
          href="https://huggingface.co/spaces/harness-hub/traj-analyser"
          target="_blank"
          rel="noreferrer"
        >
          Trajectory analyser <ArrowUpRight size={14} />
        </a>
      </p>
    </>
  )
}
function Baseline({ suite }: { suite: Suite }) {
  const now = summary('candidate', suite)
  const base = summary('oxen', suite)
  return (
    <>
      <h3>{suites[suite]}</h3>
      <table className="baseline-table">
        <thead>
          <tr>
            <th>Metric</th>
            <th>Baseline</th>
            <th>Oxen</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <th>Trials passed</th>
            <td>
              {base.passes}/{base.count}
            </td>
            <td>
              {now.passes}/{now.count}
            </td>
          </tr>
          <tr>
            <th>Pass rate</th>
            <td>{percent(base.score)}</td>
            <td>{percent(now.score)}</td>
          </tr>
          <tr>
            <th>Cost per trial</th>
            <td>{usd(base.cost)}</td>
            <td>{usd(now.cost)}</td>
          </tr>
          <tr>
            <th>Output tokens</th>
            <td>{Math.round(base.output).toLocaleString()}</td>
            <td>{Math.round(now.output).toLocaleString()}</td>
          </tr>
        </tbody>
      </table>
      <p>
        Pass rate, cost and output give each task equal weight within its suite and each selected
        suite equal weight overall. Cost uses the same reference prices for both builds.
      </p>
      {suite !== 'terminal-bench-2.1' && (
        <p>Oxen had one attempt per DeepSWE task. The baseline had three.</p>
      )}
    </>
  )
}

function Metrics({
  suite,
  data,
  inspect,
  compare,
}: {
  compare: () => void
  suite: Suite
  data: Run[]
  inspect: (r: Run) => void
}) {
  const now = summary('candidate', suite),
    base = summary('oxen', suite)
  const attempts = [...new Set(data.map((r) => r.task))]
    .map((id) => {
      const list = data.filter((r) => r.task === id)
      return list.find((r) => r.score) ?? list[0]
    })
    .sort((a, b) => b.score - a.score)
  const solved = attempts.filter((r) => r.score).length
  const change = (k: 'output' | 'cost') => (now[k] / base[k] - 1) * 100
  return (
    <section className="card metrics" aria-label="Oxen compared with baseline">
      <div title={'Oxen baseline · ' + percent(base.score)}>
        <span>
          <CheckCircle2 />
          Pass rate
        </span>
        <strong>
          {percent(now.score)}
          <Delta compare={compare} value={(now.score - base.score) * 100} positive suffix=" pp" />
        </strong>
      </div>
      <div title={'Oxen baseline · ' + usd(base.cost)}>
        <span>
          <Coins />
          Cost per trial
        </span>
        <strong>
          {usd(now.cost)}
          <Delta compare={compare} value={change('cost')} />
        </strong>
      </div>
      <div title={'Oxen baseline · ' + compact(Math.round(base.output))}>
        <span>
          <ChartNoAxesColumn />
          Output tokens
        </span>
        <strong>
          {compact(Math.round(now.output))}
          <Delta compare={compare} value={change('output')} />
        </strong>
      </div>
      <div>
        <span>
          <Target />
          Tasks solved
        </span>
        <strong>
          {solved}
          <em>/ {now.tasks}</em>
          <span className="task-meter">
            {attempts.map((run) => (
              <button
                key={run.task}
                className={run.score ? 'solved' : ''}
                onClick={() => inspect(run)}
                title={title(run.task) + ' · ' + (run.score ? 'Passed' : 'Failed')}
              />
            ))}
          </span>
        </strong>
      </div>
    </section>
  )
}
function App() {
  const [page, setPage] = useState(current)
  const [suite, setSuite] = useState<Suite>('all')
  const [publicBoard, setPublic] = useState(false)
  const official = page.key === 'leaderboard' && publicBoard
  const [stack, update] = useState<Detail[]>(linkedTrial)
  const sheet = stack.at(-1)
  const show = (d: Detail) => update((old) => [...old, d])
  const inspect = (id: string) => show({ kind: 'Harness results', id })
  const inspectRun = (run: Run) => {
    if (page.key === 'traces') history.replaceState(null, '', '#traces/' + run.key)
    show({ kind: 'Trial trace', run })
  }
  const closeTrace = () => {
    if (page.key === 'traces') history.replaceState(null, '', '#traces')
    update([])
  }
  const inspectTask = (id: string) => show({ kind: 'Task details', id })
  useEffect(() => {
    const change = () => {
      setPage(current())
      setPublic(false)
      update(linkedTrial())
      window.scrollTo(0, 0)
    }
    window.addEventListener('hashchange', change)
    return () => window.removeEventListener('hashchange', change)
  }, [])
  const rows = useMemo(() => rank(suite), [suite])
  const results = useMemo(() => standings(rows, official), [rows, official])
  const data = local.filter((r) => r.id === 'candidate' && inSuite(suite, r))
  const csv = [
    'rank,harness,pass_rate,cost_per_trial,graded_trials',
    ...results.map((r) => [r.place, name(r.id), r.score, r.cost, r.count].join(',')),
  ].join('\n')
  return (
    <>
      <header>
        <div className="frame topbar">
          <a className="brand" href="#overview">
            <img width="40" height="40" alt="Oxen Bench" src="./oxen.svg" />
          </a>
          <nav>
            {pages.map(({ label, key, icon: Icon }) => (
              <a key={key} href={'#' + key} aria-current={page.key === key ? 'page' : undefined}>
                <Icon />
                {label}
              </a>
            ))}
          </nav>
          <div className="actions">
            <button
              className="method"
              aria-label="Methodology"
              onClick={() => show({ kind: 'Methodology' })}
            >
              <BookOpen />
              <span>Methodology</span>
            </button>
            <a
              className="export"
              aria-label="Export leaderboard CSV"
              title={'Download ' + (official ? 'public' : 'matched') + ' leaderboard CSV'}
              href={'data:text/csv;charset=utf-8,' + encodeURIComponent(csv)}
              download={'oxen-bench-' + (official ? 'public' : suite) + '.csv'}
            >
              <Download />
              <span>Export</span>
            </a>
          </div>
        </div>
      </header>
      <main className="frame">
        <div className="hero">
          <Terrain />
          <div className="title">
            <h1>{page.title}</h1>
            <span className="pilot">
              <i />
              {official ? 'Public board' : 'Local pilot'}
            </span>
          </div>
          <div className="context">
            {!official && (
              <Pick
                icon={<Layers3 size={16} />}
                label="Benchmark suite"
                value={suite}
                onChange={setSuite}
                options={suites}
              />
            )}
            <span>
              <Cpu />
              DeepSeek V4.1 Flash <b>·</b> Low effort
            </span>
            <span>
              <CalendarDays />
              {new Date(snapshot.date + 'T00:00:00').toLocaleDateString('en-US', {
                month: 'short',
                day: 'numeric',
                year: 'numeric',
              })}
            </span>
          </div>
        </div>
        {page.key === 'overview' ? (
          <>
            <Metrics
              compare={() => show({ kind: 'Oxen vs baseline' })}
              data={data}
              suite={suite}
              inspect={inspectRun}
            />
            <div className="dashboard">
              <Pareto rows={rows} inspect={inspect} />
              <Leaders rows={rows} inspect={inspect} all={() => (location.hash = 'leaderboard')} />
              <Breakdown
                suite={suite}
                openTask={(id, peer) => show({ kind: 'Task details', id, peer })}
              />
              <Distribution
                data={data}
                drill={(items) => show({ kind: 'Selected trials', items })}
              />
            </div>
          </>
        ) : page.key === 'leaderboard' ? (
          <Board source={results} inspect={inspect} official={official} setOfficial={setPublic} />
        ) : page.key === 'tasks' ? (
          <Tasks key={suite} suite={suite} inspectTask={inspectTask} />
        ) : (
          <Traces key={suite} suite={suite} inspectRun={inspectRun} />
        )}
        <footer>
          <span>
            {official ? 'Public leaderboard snapshot' : 'Oxen local pilot · Unofficial results'}
          </span>
          <button onClick={() => show({ kind: 'Methodology' })}>
            Data & methodology <ArrowUpRight size={14} />
          </button>
        </footer>
      </main>
      {sheet?.kind === 'Trial trace' ? (
        <Suspense fallback={<Dialog title="Loading trace…" close={closeTrace} />}>
          <TraceDialog
            key={sheet.run.key}
            run={sheet.run}
            close={closeTrace}
            back={stack.length > 1 ? () => update((old) => old.slice(0, -1)) : undefined}
          />
        </Suspense>
      ) : (
        sheet && (
          <Dialog title={sheet.kind} close={() => update([])} key={stack.length}>
            <div className="pad">
              {stack.length > 1 && (
                <button className="link back" onClick={() => update((old) => old.slice(0, -1))}>
                  <ArrowLeft size={14} />
                  {stack.at(-2)?.kind}
                </button>
              )}
              {sheet.kind === 'Oxen vs baseline' ? (
                <Baseline suite={suite} />
              ) : sheet.kind === 'Task details' ? (
                <TaskDetail
                  id={sheet.id}
                  initial={sheet.initial}
                  peer={sheet.peer}
                  inspectRun={inspectRun}
                />
              ) : sheet.kind === 'Harness results' ? (
                <Harness
                  id={sheet.id}
                  official={official}
                  suite={suite}
                  openTask={(id) => show({ kind: 'Task details', id, initial: sheet.id })}
                />
              ) : sheet.kind === 'Selected trials' ? (
                <RunList items={sheet.items} inspectRun={inspectRun} />
              ) : (
                <Method />
              )}
            </div>
          </Dialog>
        )
      )}
    </>
  )
}
createRoot(document.getElementById('root')!).render(<App />)
