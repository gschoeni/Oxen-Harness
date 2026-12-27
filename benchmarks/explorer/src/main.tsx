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
  GitBranch,
  History,
  Layers3,
  LayoutGrid,
  Radio,
  ListChecks,
  Target,
  Trophy,
} from 'lucide-react'
import '@fontsource-variable/inter'
import { Breakdown, Distribution, Leaders, Pareto } from './Charts'
import { Board, Harness, RunList, TaskDetail, SuiteTaskDetail, Tasks, Traces } from './Explore'
import { ReportHistory, watchReports } from './Reports'
import { Results, resultCsv, SuiteMetrics } from './Results'
import { Terrain } from './Terrain'
import { Delta, Dialog, Pick } from './ui'
import {
  buildLabels,
  harnessName,
  runDate,
  compact,
  inSuite,
  latestBuild,
  local,
  name,
  title,
  percent,
  previous,
  rank,
  standings,
  snapshot,
  suites,
  summary,
  suiteResults,
  type HarborReport,
  usd,
  type Build,
  type Report,
  type Run,
  type Suite,
} from './stats'
import './brand.css'
import './style.css'

const Live = lazy(() => import('./Live'))
const TraceDialog = lazy(() => import('./TraceDialog'))

const pages = [
  { key: 'overview', label: 'Overview', title: 'Benchmark overview', icon: LayoutGrid },
  { key: 'results', label: 'Results', title: 'Suite results', icon: ChartNoAxesColumn },
  { key: 'tasks', label: 'Tasks', title: 'Task library', icon: ListChecks },
  { key: 'live', label: 'Live', title: 'Live conversations', icon: Radio },
  { key: 'traces', label: 'Traces', title: 'Trace explorer', icon: Activity },
  { key: 'leaderboard', label: 'Leaderboard', title: 'Leaderboard', icon: Trophy },
]
const current = () => pages.find((p) => location.hash.split('/')[0] === '#' + p.key) ?? pages[0]
type Detail =
  | { kind: 'Methodology' }
  | { kind: 'Run history' }
  | { kind: 'Compare runs' }
  | { kind: 'Harness results'; id: string; frontier?: boolean }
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
      <h3>Suite results</h3>
      <p>
        The dashboard follows the latest evaluation across the 195-task catalog. The matched
        comparison includes only tasks with at least one graded attempt. Queued tasks, exclusions
        and ungraded attempts contribute no score. The public release uses three grades per task. A
        partial result has no official rank.
      </p>
      <p>
        All grades count toward pass rate. The Pareto frontier uses only tasks with complete usage
        for every attempt, so its pass rates can differ from the leaderboard. Cost and output
        summaries use the trials with recorded usage.
      </p>
      <h3>Six-task pilot</h3>
      <p>
        Oxen and 25 public harnesses attempted the same six tasks on DeepSeek V4.1 Flash at low
        effort. This small local comparison is exploratory. Oxen has no official score.
      </p>
      <p>
        We average graded trials for each task, then average tasks within each suite and give the
        two suites equal weight. A matched run needs graded trials on all six tasks. Standalone
        editing and workflow evaluations stay separate from this comparison.
      </p>
      <h3>Costs and changes</h3>
      <p>
        Reference costs per million tokens are $0.13 for new input, $0.002 for cached input and
        $0.59 for output. Each pilot compares with the preceding matched pilot. Pass rate changes
        use percentage points (pp). A task counts as solved if any trial passed.
      </p>
      <h3>Sources</h3>
      <p>
        The public board uses full-suite scores and costs from the published snapshot. The public
        board assigns shared ranks when the bootstrap interval for the score difference includes
        zero. Matched comparisons use three scored attempts per public task from the release export.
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
function Comparison({ suite, build }: { suite: Suite; build: Build }) {
  const base = previous[build]
  const columns = [summary(base, suite), summary(build, suite)]
  return (
    <>
      <h3>{suites[suite]}</h3>
      <table className="baseline-table">
        <thead>
          <tr>
            <th>Metric</th>
            <th>{base === 'oxen' ? 'Baseline' : buildLabels[base]}</th>
            <th>{buildLabels[build]}</th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <th>Trials passed</th>
            {columns.map((r) => (
              <td key={r.id}>
                {r.passes}/{r.count}
              </td>
            ))}
          </tr>
          <tr>
            <th>Pass rate</th>
            {columns.map((r) => (
              <td key={r.id}>{percent(r.score)}</td>
            ))}
          </tr>
          <tr>
            <th>Cost per trial</th>
            {columns.map((r) => (
              <td key={r.id}>{usd(r.cost)}</td>
            ))}
          </tr>
          <tr>
            <th>Output tokens</th>
            {columns.map((r) => (
              <td key={r.id}>{Math.round(r.output).toLocaleString()}</td>
            ))}
          </tr>
        </tbody>
      </table>
      <p>
        Pass rate, cost and output give each task equal weight within its suite and each selected
        suite equal weight overall. Cost uses the same reference prices for both builds.
      </p>
      {suite !== 'terminal-bench-2.1' && (
        <p>A task with more attempts has the same weight as another task in its suite.</p>
      )}
    </>
  )
}

function Metrics({
  build,
  suite,
  data,
  inspect,
  compare,
}: {
  compare: () => void
  build: Build
  suite: Suite
  data: Run[]
  inspect: (r: Run) => void
}) {
  const now = summary(build, suite)
  const base = summary(previous[build], suite)
  const against = base.id === 'oxen' ? 'baseline' : 'previous run'
  const attempts = [...new Set(data.map((r) => r.task))]
    .map((id) => {
      const list = data.filter((r) => r.task === id)
      return list.find((r) => r.score) ?? list[0]
    })
    .sort((a, b) => b.score - a.score)
  const solved = attempts.filter((r) => r.score).length
  const change = (k: 'output' | 'cost') => (now[k] / base[k] - 1) * 100
  return (
    <section className="card metrics" aria-label={'Oxen compared with ' + against}>
      <div title={name(base.id) + ' · ' + percent(base.score)}>
        <span>
          <CheckCircle2 />
          Pass rate
        </span>
        <strong>
          {percent(now.score)}
          <Delta
            against={against}
            compare={compare}
            value={(now.score - base.score) * 100}
            positive
            suffix=" pp"
          />
        </strong>
      </div>
      <div title={name(base.id) + ' · ' + usd(base.cost)}>
        <span>
          <Coins />
          Cost per trial
        </span>
        <strong>
          {usd(now.cost)}
          <Delta against={against} compare={compare} value={change('cost')} />
        </strong>
      </div>
      <div title={name(base.id) + ' · ' + compact(Math.round(base.output))}>
        <span>
          <ChartNoAxesColumn />
          Output tokens
        </span>
        <strong>
          {compact(Math.round(now.output))}
          <Delta against={against} compare={compare} value={change('output')} />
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
function App({ reports, error }: { reports: Report[]; error: boolean }) {
  const [page, setPage] = useState(current)
  const [chosen, choose] = useState<Build>()
  const [suite, setSuite] = useState<Suite>('all')
  const isResults = page.key === 'results'
  const isLive = page.key === 'live'
  const [, liveId, liveTask] = location.hash.split('/')
  const batches = reports.filter((r): r is HarborReport => r.kind === 'harbor' && !!r.batch)
  const watching = batches.find((r) => r.batch?.pending.length) ?? batches[0]
  const batch = isLive
    ? (batches.find((r) => r.id === liveId) ?? watching)
    : (batches.find((r) => r.id === chosen) ?? batches[0])
  const pilot = chosen && buildLabels[chosen] ? chosen : undefined
  const isBatch = !!batch && (!pilot || isResults)
  const build = isBatch ? batch.id : (pilot ?? latestBuild)
  const setBuild = (id: Build) => choose(id === (batches[0]?.id ?? latestBuild) ? undefined : id)
  const batchLabels = Object.fromEntries(
    batches.map((r, i) => [r.id, i ? runDate(r.at) : 'Latest evaluation']),
  )
  const options = batches.length
    ? {
        ...batchLabels,
        ...Object.fromEntries(
          Object.entries(buildLabels).map(([id, label]) => [id, 'Pilot · ' + label]),
        ),
      }
    : buildLabels
  const progress = useMemo(
    () => suiteResults(batch, isLive ? 'all' : suite),
    [batch, suite, isLive],
  )
  const view = isBatch ? progress : undefined
  const date = reports.find((r) => r.id === build)?.at ?? snapshot.date + 'T00:00:00'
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
  const pilotRows = useMemo(() => (view ? [] : rank(suite, build)), [suite, build, view, reports])
  const matched = view?.table ?? pilotRows
  const results = useMemo(() => standings(matched, official), [matched, official])
  const exportName = isResults
    ? 'results-' + suite
    : official
      ? 'public'
      : (build === latestBuild ? 'latest' : build === previous[latestBuild] ? 'previous' : build) +
        '-' +
        suite
  const data = view?.items ?? local.filter((r) => r.id === build && inSuite(suite, r))
  const task = sheet?.kind === 'Task details' && view?.scored.find((t) => t.task === sheet.id)
  const csv = isResults
    ? resultCsv(progress)
    : [
        'rank,harness,pass_rate,cost_per_trial,graded_trials',
        ...results.map((r) => [r.place, harnessName(r.id), r.score, r.cost, r.count].join(',')),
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
                {key === 'live' && !!watching?.batch?.pending.length && (
                  <span className="live-count" aria-hidden="true">
                    {watching.batch.pending.length}
                  </span>
                )}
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
            {isLive ? (
              <a className="export" href="#results">
                <ChartNoAxesColumn />
                <span>Results</span>
              </a>
            ) : (
              <a
                className="export"
                aria-label={isResults ? 'Export results CSV' : 'Export leaderboard CSV'}
                title={
                  isResults
                    ? 'Download task results'
                    : 'Download ' + (official ? 'public' : 'matched') + ' leaderboard CSV'
                }
                href={'data:text/csv;charset=utf-8,' + encodeURIComponent(csv)}
                download={'oxen-bench-' + exportName + '.csv'}
              >
                <Download />
                <span>Export</span>
              </a>
            )}
          </div>
        </div>
      </header>
      <main className="frame">
        {error && (
          <p role="alert">
            Oxen Bench couldn’t refresh reports. Showing the last available results.
          </p>
        )}
        {isLive ? (
          <Suspense fallback={<p className="empty">Opening live activity…</p>}>
            <Live
              key={batch?.id}
              view={progress}
              report={batch?.id}
              selected={liveTask}
              inspect={inspectRun}
            />
          </Suspense>
        ) : (
          <>
            <div className="hero">
              <Terrain />
              <div className="title">
                <h1>{page.title}</h1>
                <span className="pilot">
                  <i />
                  {official
                    ? 'Public board'
                    : isResults || isBatch
                      ? 'Local evaluation'
                      : page.key === 'traces'
                        ? 'All runs'
                        : 'Six-task pilot'}
                </span>
              </div>
              <div className="context">
                {isResults && batches.length > 1 && batch && (
                  <Pick
                    label="Evaluation batch"
                    value={batch.id}
                    onChange={setBuild}
                    options={batchLabels}
                  />
                )}
                {!official && !isResults && page.key !== 'traces' && (
                  <Pick
                    icon={<GitBranch size={16} />}
                    label="Oxen run"
                    value={build}
                    onChange={setBuild}
                    options={options}
                  />
                )}
                {!official && (
                  <Pick
                    icon={<Layers3 size={16} />}
                    label="Benchmark suite"
                    value={suite}
                    onChange={setSuite}
                    options={suites}
                  />
                )}
                {!official && (
                  <button
                    className="pick"
                    aria-label="Run history"
                    onClick={() => show({ kind: 'Run history' })}
                  >
                    <History size={16} /> Run history
                  </button>
                )}
                <span>
                  <Cpu />
                  DeepSeek V4.1 Flash <b>·</b> Low effort
                </span>
                <span>
                  <CalendarDays />
                  {isBatch && !official
                    ? 'Updated ' + runDate(batch.at)
                    : new Date(official ? snapshot.date + 'T00:00:00' : date).toLocaleDateString(
                        'en-US',
                        {
                          month: 'short',
                          day: 'numeric',
                          year: 'numeric',
                        },
                      )}
                </span>
              </div>
            </div>
            {isResults ? (
              <Results
                report={batch}
                view={progress}
                inspect={(items) =>
                  items.length === 1
                    ? inspectRun(items[0])
                    : show({ kind: 'Selected trials', items })
                }
              />
            ) : page.key === 'overview' ? (
              <>
                {view ? (
                  <>
                    <SuiteMetrics view={view} />
                    <a className="coverage-link" href="#results">
                      <span>
                        {view.graded} of {view.eligible.length} tasks · {view.count} of{' '}
                        {view.planned} trials graded
                      </span>
                      <span>
                        View results <ArrowUpRight size={15} />
                      </span>
                    </a>
                  </>
                ) : (
                  <Metrics
                    build={build}
                    compare={() => show({ kind: 'Compare runs' })}
                    data={data}
                    suite={suite}
                    inspect={inspectRun}
                  />
                )}
                {view && !view.graded ? (
                  <section className="card pad">
                    <h2>Waiting for the first grade.</h2>
                    <p>Charts will appear as soon as a task is graded.</p>
                  </section>
                ) : (
                  <div className="dashboard">
                    <Pareto
                      rows={view?.plot ?? pilotRows}
                      inspect={(id) => show({ kind: 'Harness results', id, frontier: true })}
                      coverage={view?.chartTasks.length}
                    />
                    <Leaders
                      rows={matched}
                      inspect={inspect}
                      all={() => (location.hash = 'leaderboard')}
                    />
                    <Breakdown
                      key={view ? 'suite' : 'pilot'}
                      view={view}
                      build={build}
                      suite={suite}
                      openTask={(id, peer) => show({ kind: 'Task details', id, peer })}
                    />
                    <Distribution
                      data={data}
                      drill={(items) => show({ kind: 'Selected trials', items })}
                    />
                  </div>
                )}
              </>
            ) : page.key === 'leaderboard' ? (
              <Board
                graded={view?.graded}
                source={results}
                inspect={inspect}
                official={official}
                setOfficial={setPublic}
              />
            ) : page.key === 'tasks' ? (
              <Tasks
                view={view}
                build={build}
                key={suite + (view ? 'suite' : 'pilot')}
                suite={suite}
                inspectTask={inspectTask}
              />
            ) : (
              <Traces
                selection={batches.length ? { build, options, setBuild } : undefined}
                key={suite}
                suite={suite}
                inspectRun={inspectRun}
              />
            )}
            <footer>
              <span>
                {official ? 'Public leaderboard snapshot' : 'Oxen Bench · Unofficial results'}
              </span>
              <button onClick={() => show({ kind: 'Methodology' })}>
                Data & methodology <ArrowUpRight size={14} />
              </button>
            </footer>{' '}
          </>
        )}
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
              {sheet.kind === 'Run history' ? (
                <ReportHistory
                  reports={reports}
                  select={(id) => {
                    const selected = batches.find((r) => r.id === id)
                    setBuild(id)
                    update([])
                    location.hash = selected ? 'results' : 'overview'
                  }}
                />
              ) : sheet.kind === 'Compare runs' ? (
                <Comparison suite={suite} build={build} />
              ) : sheet.kind === 'Task details' && task ? (
                <SuiteTaskDetail
                  task={task}
                  peer={sheet.peer ?? sheet.initial}
                  inspectRun={inspectRun}
                />
              ) : sheet.kind === 'Task details' ? (
                <TaskDetail
                  id={sheet.id}
                  initial={sheet.initial ?? build}
                  peer={sheet.peer}
                  inspectRun={inspectRun}
                />
              ) : sheet.kind === 'Harness results' ? (
                <Harness
                  matched={sheet.frontier ? view?.chartTasks : view?.scored}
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
const root = createRoot(document.getElementById('root')!)
watchReports((reports, error) => root.render(<App reports={reports} error={error} />))
