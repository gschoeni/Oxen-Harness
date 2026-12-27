import { useState } from 'react'
import {
  CheckCircle2,
  ArrowUpRight,
  ChevronRight,
  ListChecks,
  TextCursorInput,
  Coins,
} from 'lucide-react'
import { Segments, SearchBox } from './Explore'
import { Pick, Avatar } from './ui'
import {
  name,
  compact,
  hasUsage,
  usd,
  percent,
  suites,
  title,
  runDate,
  type SuiteView,
  taskUrl,
  type HarborReport,
  type Run,
} from './stats'

const order = ['Failed', 'Mixed', 'Passed', 'In progress', 'Ungraded', 'Queued', 'Excluded']
export function SuiteMetrics({ view }: { view: SuiteView }) {
  const { count, passes, table } = view
  const oxen = table.find((r) => r.id === view.id)
  return (
    <>
      <section className="card metrics">
        <div>
          <span>
            <ListChecks />
            Trials passed
          </span>
          <strong>
            {passes} / {count}
          </strong>
        </div>
        <div>
          <span>
            <CheckCircle2 />
            Weighted pass rate
          </span>
          <strong>{oxen ? percent(oxen.score) : '—'}</strong>
        </div>
        <div>
          <span>
            <Coins />
            Reference cost / trial
          </span>
          <strong>{view.cost !== undefined ? usd(view.cost) : '—'}</strong>
        </div>
        <div>
          <span>
            <TextCursorInput />
            Output tokens / trial
          </span>
          <strong>{view.output === undefined ? '—' : compact(Math.round(view.output))}</strong>
        </div>
      </section>
      {view.missingUsage > 0 && (
        <p className="caption">
          Cost and output cover {count - view.missingUsage} of {count} graded trials. Grades with
          missing usage still count toward pass rate.
        </p>
      )}
    </>
  )
}

export function resultCsv(view: SuiteView) {
  return [
    'suite,task,status,graded,passed,interrupted,total_reference_usd',
    ...view.tasks.map((t) =>
      [
        t.suite,
        t.task,
        t.status,
        t.trials.length,
        t.passes,
        t.interrupted,
        t.trials.length && t.trials.every(hasUsage)
          ? t.trials.reduce((n, r) => n + r.cost, 0).toFixed(8)
          : '',
      ].join(','),
    ),
  ].join('\n')
}

export function Results({
  report,
  view,
  inspect,
}: {
  report?: HarborReport
  view: SuiteView
  inspect: (items: Run[]) => void
}) {
  const [tab, switchTab] = useState(0)
  const [query, search] = useState('')
  const [status, filter] = useState('all')
  if (!report?.batch)
    return (
      <section className="card pad">
        <h2>No suite results yet</h2>
        <p>
          Run the local evaluation to see graded tasks here. The six-task pilot is available in
          Overview.
        </p>
      </section>
    )
  const { tasks, table, count, graded, eligible, planned } = view
  const excluded = tasks.length - eligible.length
  const pending = tasks.filter((t) => t.status === 'In progress').length
  const ungraded = tasks.filter((t) => t.status === 'Ungraded').length
  const list = tasks
    .filter(
      (t) =>
        (status === 'all' || t.status === status) &&
        [title(t.task), t.task, t.tag].join(' ').toLowerCase().includes(query.toLowerCase()),
    )
    .sort(
      (a, b) => order.indexOf(a.status) - order.indexOf(b.status) || a.task.localeCompare(b.task),
    )
  return (
    <>
      <section className="card suite-progress">
        <div className="split wrap">
          <h2>
            {graded} of {eligible.length} eligible tasks graded
          </h2>
          <span className="muted">Updated {runDate(report.at)}</span>
        </div>
        <div className="task-strip" aria-hidden="true">
          {[...tasks]
            .sort((a, b) => order.indexOf(a.status) - order.indexOf(b.status))
            .map((t) => (
              <i key={t.task} data-state={t.status} />
            ))}
        </div>
        <div className="split wrap">
          <span>
            {pending} in progress · {ungraded} ungraded · {excluded} excluded
          </span>
          <span>
            {count} of {planned} planned trials graded
          </span>
        </div>
      </section>
      <SuiteMetrics view={view} />
      <div className="toolbar suite-tools">
        <Segments choice={tab} change={switchTab} labels={['Task results', 'Compare harnesses']} />
        {!tab && (
          <div className="controls">
            <Pick
              label="Result status"
              options={{ all: 'All statuses', ...Object.fromEntries(order.map((s) => [s, s])) }}
              value={status}
              onChange={filter}
            />
            <SearchBox value={query} change={search} placeholder="Find a task" />
          </div>
        )}
      </div>
      <section className="card table-card suite-table">
        {tab ? (
          <>
            <div className="card-head wrap">
              <h2>Matched comparison</h2>
              <span className="muted">Unofficial · {graded} tasks</span>
            </div>
            <p className="explain">
              Only tasks with an Oxen grade count here. Public harnesses have three attempts per
              task. We average attempts within tasks, then weight each represented suite equally.
              Costs use the same token prices. Rankings can change as coverage grows.
            </p>
            {table.map((r, i) => (
              <div
                key={r.id}
                className={'comparison-line ' + (r.id === report.id ? 'highlight' : '')}
              >
                <span>{i + 1}</span>
                <Avatar id={r.id} />
                <b>{r.id === report.id ? 'Oxen' : name(r.id)}</b>
                <span className="suite-bar">
                  <i style={{ width: percent(r.score) }} />
                </span>
                <span>{percent(r.score)}</span>
                <span>{r.cost === null ? '—' : usd(r.cost)}</span>
                <span className="muted">{r.count} trials</span>
              </div>
            ))}
            {!table.length && <p className="empty">Waiting for the first grade.</p>}
          </>
        ) : (
          <>
            <div className="card-head wrap">
              <h2>
                Tasks <span className="badge">{list.length}</span>
              </h2>
              <span className="muted">Open a graded task to inspect its trace</span>
            </div>
            {list.map((t) => {
              const body = (
                <>
                  <span data-state={t.status}>{t.status}</span>
                  <span className="suite-name">
                    <b>{title(t.task)}</b>
                    <small>
                      {suites[t.suite]} · {t.tag}
                      {t.interrupted > 0 && <span> · {t.interrupted} interrupted</span>}
                    </small>
                  </span>
                  {t.trials.length > 0 && (
                    <span>
                      {t.passes} / {t.trials.length} passed
                    </span>
                  )}
                </>
              )
              return t.status === 'In progress' ? (
                <a className="suite-item" key={t.task} href={'#live/' + report.id + '/' + t.task}>
                  {body}
                  <span className="link">Watch live</span>
                  <ChevronRight size={15} />
                </a>
              ) : t.trials.length ? (
                <button className="suite-item" key={t.task} onClick={() => inspect(t.trials)}>
                  {body}
                  <ChevronRight size={15} />
                </button>
              ) : t.status === 'Excluded' ? (
                <div key={t.task} className="suite-item">
                  {body}
                </div>
              ) : (
                <a
                  className="suite-item"
                  key={t.task}
                  target="_blank"
                  rel="noreferrer"
                  href={taskUrl(t)}
                >
                  {body}
                  <ArrowUpRight size={15} />
                </a>
              )
            })}
            {!list.length && <p className="empty">No tasks match this filter.</p>}
          </>
        )}
      </section>
    </>
  )
}
