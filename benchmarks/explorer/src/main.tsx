import { useEffect, useState } from 'react'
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
import { Board, Harness, RunList, TaskDetail, Tasks, Trace, Traces } from './Explore'
import { Terrain } from './Terrain'
import { Delta, Dialog, Pick } from './ui'
import {
  compact,
  inSuite,
  local,
  name,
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
import './style.css'

const pages = [
  { key: 'overview', label: 'Overview', title: 'Benchmark overview', icon: LayoutGrid },
  { key: 'tasks', label: 'Tasks', title: 'Task library', icon: ListChecks },
  { key: 'traces', label: 'Traces', title: 'Trace explorer', icon: Activity },
  { key: 'leaderboard', label: 'Leaderboard', title: 'Leaderboard', icon: Trophy },
]
const current = () => pages.find((p) => location.hash === '#' + p.key) ?? pages[0]
type Detail =
  | { kind: 'Methodology' }
  | { kind: 'Harness results'; id: string }
  | { kind: 'Task details'; id: string; initial?: string; peer?: string }
  | { kind: 'Trial trace'; run: Run }
  | { kind: 'Selected trials'; items: Run[] }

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
        Local traces show tool names, selected targets and results with private content removed.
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
function Metrics({
  suite,
  data,
  inspect,
}: {
  suite: Suite
  data: Run[]
  inspect: (r: Run) => void
}) {
  const now = summary('candidate', suite),
    base = summary('oxen', suite)
  const solved = new Set(data.filter((r) => r.score).map((r) => r.task)).size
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
          <Delta value={(now.score - base.score) * 100} positive suffix=" pp" />
        </strong>
      </div>
      <div title={'Oxen baseline · ' + usd(base.cost)}>
        <span>
          <Coins />
          Cost per trial
        </span>
        <strong>
          {usd(now.cost)}
          <Delta value={change('cost')} />
        </strong>
      </div>
      <div title={'Oxen baseline · ' + compact(Math.round(base.output))}>
        <span>
          <ChartNoAxesColumn />
          Output tokens
        </span>
        <strong>
          {compact(Math.round(now.output))}
          <Delta value={change('output')} />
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
            {[...new Set(data.map((r) => r.task))]
              .sort(
                (a, b) =>
                  Number(data.some((r) => r.task === b && r.score)) -
                  Number(data.some((r) => r.task === a && r.score)),
              )
              .map((id) => {
                const list = data.filter((r) => r.task === id)
                const run = list.find((r) => r.score) ?? list[0]
                return (
                  <button
                    key={id}
                    className={run.score ? 'solved' : ''}
                    onClick={() => inspect(run)}
                    title={id + ' · ' + (run.score ? 'Passed' : 'Failed')}
                  />
                )
              })}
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
  const [stack, update] = useState<Detail[]>([])
  const sheet = stack.at(-1)
  const show = (d: Detail) => update((old) => [...old, d])
  const inspect = (id: string) => show({ kind: 'Harness results', id })
  const inspectRun = (run: Run) => show({ kind: 'Trial trace', run })
  const inspectTask = (id: string) => show({ kind: 'Task details', id })
  useEffect(() => {
    const change = () => {
      setPage(current())
      setPublic(false)
      update([])
      window.scrollTo(0, 0)
    }
    window.addEventListener('hashchange', change)
    return () => window.removeEventListener('hashchange', change)
  }, [])
  const rows = rank(suite)
  const data = local.filter((r) => r.id === 'candidate' && inSuite(suite, r))
  const csv = [
    'rank,harness,pass_rate,cost_per_trial,graded_trials',
    ...standings(suite, official).map((r) =>
      [r.place, name(r.id), r.score, r.cost, r.count].join(','),
    ),
  ].join('\n')
  return (
    <>
      <header>
        <div className="frame topbar">
          <a className="brand" href="#overview">
            <img width="33" height="33" alt="" src="./oxen.svg" />
            Oxen Bench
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
            <Metrics data={data} suite={suite} inspect={inspectRun} />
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
          <Board suite={suite} inspect={inspect} official={official} setOfficial={setPublic} />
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
      {sheet && (
        <Dialog title={sheet.kind} close={() => update([])} key={stack.length}>
          <div className="pad">
            {stack.length > 1 && (
              <button className="link back" onClick={() => update((old) => old.slice(0, -1))}>
                <ArrowLeft size={14} />
                {stack.at(-2)?.kind}
              </button>
            )}
            {sheet.kind === 'Trial trace' ? (
              <Trace run={sheet.run} />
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
      )}
    </>
  )
}
createRoot(document.getElementById('root')!).render(<App />)
