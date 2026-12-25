import { ChevronRight } from 'lucide-react'
import { buildLabels, installReports, percent, runDate, summary, usd, type Report } from './stats'

// The local server adds this machine's CLI summaries only for a same-origin
// request. Static deployments return the portable reports from the build.
export function watchReports(render: (reports: Report[], error: boolean) => void) {
  let reports: Report[] = []
  let etag = ''
  let last = ''
  let failed = false
  let busy = false
  async function refresh() {
    if (busy || (last && document.hidden) || document.querySelector('dialog[open]')) return
    busy = true
    try {
      const response = await fetch('./oxen-runs.json', {
        mode: 'same-origin',
        cache: 'no-store',
        signal: AbortSignal.timeout(5000),
        headers: { 'X-Oxen-Bench': 'runs', ...(etag ? { 'If-None-Match': etag } : {}) },
      })
      if (response.status !== 304) {
        if (!response.ok) throw new Error('Benchmark feed unavailable')
        const text = await response.text()
        if (text !== last) {
          const next: Report[] = JSON.parse(text)
          next.sort((a, b) => b.at - a.at)
          reports = installReports(next)
          last = text
          render(reports, false)
          failed = false
        }
        etag = response.headers.get('ETag') ?? ''
      }
      if (failed) render(reports, false)
      failed = false
    } catch {
      if (!failed) render(reports, true)
      failed = true
    } finally {
      busy = false
    }
  }
  void refresh()
  window.addEventListener('focus', refresh)
  document.addEventListener('visibilitychange', refresh)
  window.setInterval(refresh, 15000)
}

function MatchedRun({
  id,
  date,
  select,
}: {
  id: string
  date: string
  select: (id: string) => void
}) {
  const { score, cost, passes, count } = summary(id, 'all')
  return (
    <button className="report-row" onClick={() => select(id)}>
      <span>
        <strong>{buildLabels[id]}</strong>
        <small>
          {percent(score)} weighted · {usd(cost)} per trial
        </small>
        <small>Harbor · {date}</small>
      </span>
      <b>
        {passes}/{count} passed
      </b>
      <ChevronRight size={16} />
    </button>
  )
}

export function ReportHistory({
  reports,
  select,
}: {
  reports: Report[]
  select: (id: string) => void
}) {
  return (
    <>
      <p className="muted">
        The latest evaluation follows new grades across the dashboard. Select an earlier batch or a
        six-task pilot to review its results.
      </p>
      {reports.map((r) => {
        if (r.kind === 'harbor' && r.batch)
          return (
            <button className="report-row" key={r.id} onClick={() => select(r.id)}>
              <span>
                <strong>Suite results</strong>
                <small>{runDate(r.at)}</small>
              </span>
              <b>
                {r.summary.passes}/{r.summary.scored} passed
              </b>
              <ChevronRight size={16} />
            </button>
          )
        if (buildLabels[r.id])
          return <MatchedRun key={r.id} id={r.id} date={runDate(r.at)} select={select} />
        const native = r.kind === 'eval'
        const count = native ? r.summary.attempts : r.summary.scored
        const passed = native ? r.summary.passed : r.summary.passes
        const title = native ? (r.suite === 'workflows-v1' ? 'Workflows' : 'Editing') : 'Harbor'
        const info = native
          ? [
              r.model,
              r.effort,
              r.draft && 'Draft ' + r.draft,
              r.summary.estimated_usd != null && usd(r.summary.estimated_usd) + ' estimated',
            ]
              .filter(Boolean)
              .join(' · ')
          : r.summary.ungraded
            ? r.summary.ungraded + ' ungraded'
            : 'Outside matched ranking'
        return (
          <div key={r.id} className="report-row">
            <span>
              <strong>{title}</strong>
              <small>{info}</small>
              <small>{runDate(r.at)}</small>
            </span>
            <b>{count ? passed + '/' + count + ' passed' : 'Ungraded'}</b>
          </div>
        )
      })}
      {['repeat', 'candidate'].map((id) => (
        <MatchedRun key={id} id={id} date="December 2026 pilot" select={select} />
      ))}
    </>
  )
}
