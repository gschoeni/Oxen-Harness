import { ChevronRight } from 'lucide-react'
import { buildLabels, installReports, runDate, summary, usd, type Report } from './stats'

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
        headers: { 'X-Oxen-Bench': 'runs', ...(etag ? { 'If-None-Match': etag } : {}) },
      })
      if (response.status !== 304) {
        if (!response.ok) throw new Error('Benchmark feed unavailable')
        const text = await response.text()
        if (text !== last) {
          const next: Report[] = JSON.parse(text)
          next.sort((a, b) => b.at - a.at)
          installReports(next)
          reports = next
          last = text
          render(reports, false)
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
        Completed evaluations appear here automatically. Only matched runs covering all six tasks
        update the leaderboard.
      </p>
      {reports.map((r) => {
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
          : (buildLabels[r.id] ??
            (r.summary.ungraded ? r.summary.ungraded + ' ungraded' : 'Outside matched ranking'))
        const body = (
          <>
            <span>
              <strong>{title}</strong>
              <small>{info}</small>
              <small>{runDate(r.at)}</small>
            </span>
            <b>{count ? passed + '/' + count + ' passed' : 'Ungraded'}</b>
          </>
        )
        return buildLabels[r.id] ? (
          <button key={r.id} className="report-row" onClick={() => select(r.id)}>
            {body}
            <ChevronRight size={16} />
          </button>
        ) : (
          <div key={r.id} className="report-row">
            {body}
          </div>
        )
      })}
      {['repeat', 'candidate'].map((id) => {
        const { passes, count } = summary(id, 'all')
        return (
          <button key={id} className="report-row" onClick={() => select(id)}>
            <span>
              <strong>Harbor</strong>
              <small>{buildLabels[id]} · December pilot</small>
            </span>
            <b>
              {passes}/{count} passed
            </b>
            <ChevronRight size={16} />
          </button>
        )
      })}
    </>
  )
}
