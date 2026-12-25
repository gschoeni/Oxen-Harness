import { useLayoutEffect, useRef, useState } from 'react'
import { ArrowRight, ChevronRight, Info, Maximize2 } from 'lucide-react'
import { Avatar, Dialog, Pick } from './ui'
import {
  breakdown,
  batchBreakdown,
  harnessName,
  hasUsage,
  title,
  buildLabels,
  display,
  frontier,
  histogram,
  localNames,
  metricNames,
  name,
  percent,
  publicNames,
  usd,
  type Axis,
  type Build,
  type Metric,
  type Run,
  type Suite,
  type Point,
  type Ranked,
  type SuiteView,
} from './stats'

const axes: Record<Axis, string> = {
  input: 'Input tokens',
  cost: 'Cost per trial',
  output: 'Output tokens',
  uncached: 'Uncached input',
}
function scale(min: number, max: number, count: number) {
  const range = max - min || Math.max(1, max / 10)
  const rough = range / count
  const size = 10 ** Math.floor(Math.log10(rough))
  const step = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find((k) => k * size >= rough)! * size
  const start = Math.max(0, Math.floor(min / step) * step)
  const n = Math.ceil((max - start) / step)
  return Array.from({ length: Math.max(1, n) + 1 }, (_, i) => start + i * step)
}
const tick = (v: number, m: Axis) =>
  m === 'cost'
    ? '$' + Number(v.toFixed(4))
    : v >= 1e6
      ? Number((v / 1e6).toFixed(1)) + 'M'
      : v >= 1000
        ? Number((v / 1e3).toFixed(1)) + 'k'
        : Math.round(v)
type ChartProps = { rows: Point[]; inspect: (id: string) => void }
function Plot({ rows, metric, inspect }: { metric: Axis } & ChartProps) {
  const host = useRef<HTMLDivElement>(null)
  const [box, resize] = useState<DOMRectReadOnly>()
  const [focus, show] = useState<string>()
  useLayoutEffect(() => {
    const hostNode = host.current
    if (!hostNode) return
    resize(hostNode.getBoundingClientRect())
    const observer = new ResizeObserver(([entry]) => resize(entry.contentRect))
    observer.observe(hostNode)
    return () => observer.disconnect()
  }, [])
  if (!box) return <div className="plot" ref={host} />
  const { width: w, height: h } = box
  const lo = 43,
    right = w - 22,
    top = 19,
    bottom = h - 31
  const xs = rows.map((r) => r[metric])
  const xt = scale(Math.min(...xs), Math.max(...xs), w > 540 ? 5 : 3)
  const ymin = Math.min(...rows.map((r) => r.score)) < 0.5 ? 0 : 0.5
  const yt = Array.from({ length: 6 }, (_, i) => ymin + ((1 - ymin) * i) / 5)
  const x = (v: number) => lo + ((v - xt[0]) / (xt[xt.length - 1] - xt[0])) * (right - lo)
  const y = (v: number) => bottom - ((v - ymin) / (1 - ymin)) * (bottom - top)
  const curve = frontier(rows, metric)
  const pts = rows.map((r) => ({
    r,
    x: x(r[metric]),
    y: y(r.score),
    featured: Boolean(localNames[r.id]),
    optimal: curve.includes(r),
  }))
  const selected = pts.find((p) => p.r.id === focus)
  const path = curve.map((row) => x(row[metric]) + ',' + y(row.score)).join(' ')
  const used = pts.map((p) => ({ l: p.x - 7, t: p.y - 7, r: p.x + 7, b: p.y + 7 }))
  const labels = pts
    .slice()
    .sort(
      (a, b) => Number(b.featured) - Number(a.featured) || Number(b.optimal) - Number(a.optimal),
    )
    .flatMap((p) => {
      if (
        !p.featured &&
        ((!p.optimal && !['codex', 'claude-code', 'goose'].includes(p.r.id)) || w < 470)
      )
        return []
      const text = harnessName(p.r.id),
        length = text.length * 6.1 + 6
      const offsets = [
        [12, 0],
        [-length - 9, 0],
        [-length / 2, 20],
        [-length / 2, -19],
      ]
      for (const [dx, dy] of offsets) {
        const l = p.x + dx,
          t = p.y + dy - 8,
          r = l + length,
          b = t + 16
        if (
          l < lo ||
          r > w - 1 ||
          t < 0 ||
          b > bottom + 8 ||
          used.some((u) => l < u.r && r > u.l && t < u.b && b > u.t)
        )
          continue
        used.push({ l, t, r, b })
        return [
          <text className={p.featured ? 'strong' : ''} key={p.r.id} x={l} y={t + 12}>
            {text}
          </text>,
        ]
      }
      return []
    })
  return (
    <div
      className="plot"
      ref={host}
      onMouseLeave={() => show(undefined)}
      aria-label={'Pass rate by ' + axes[metric]}
    >
      <svg width="100%" height="100%" aria-hidden="true">
        {yt.map((t) => (
          <g key={t}>
            <line x1={lo} x2={right} y1={y(t)} y2={y(t)} />
            <text x={lo - 11} y={y(t) + 4} textAnchor="end">
              {Math.round(t * 100)}%
            </text>
          </g>
        ))}
        {xt.map((t) => (
          <g key={t}>
            <line x1={x(t)} x2={x(t)} y1={top} y2={bottom} />
            <text x={x(t)} y={h - 6} textAnchor="middle">
              {tick(t, metric)}
            </text>
          </g>
        ))}
        <polyline
          points={path}
          strokeWidth="2"
          stroke="var(--color-border-success)"
          strokeDasharray="5 4"
          strokeLinejoin="round"
          fill="none"
        />
        {labels}
      </svg>
      {pts
        .sort((a, b) => +a.featured - +b.featured || +a.optimal - +b.optimal)
        .map((p) => (
          <button
            key={p.r.id}
            aria-label={`${harnessName(p.r.id)}, ${percent(p.r.score)}, ${display(metric, p.r[metric])}`}
            className={
              'point ' +
              (p.featured ? 'ox ' : p.optimal ? 'front ' : '') +
              (p.r.id === focus ? 'hot' : '')
            }
            style={{ left: p.x, top: p.y }}
            onMouseEnter={() => show(p.r.id)}
            onMouseLeave={() => show(undefined)}
            onFocus={() => show(p.r.id)}
            onBlur={() => show(undefined)}
            onClick={() => inspect(p.r.id)}
          />
        ))}
      {selected && (
        <div
          className="plot-tip"
          style={{
            left: Math.min(Math.max(selected.x - 88, 0), w - 190),
            top: selected.y < 104 ? selected.y + 14 : selected.y - 105,
          }}
        >
          <strong>
            <Avatar id={selected.r.id} size={16} />
            {harnessName(selected.r.id)}
          </strong>
          <span>
            Pass rate <b>{percent(selected.r.score)}</b>
          </span>
          <span>
            {axes[metric]} <b>{display(metric, selected.r[metric])}</b>
          </span>
        </div>
      )}
    </div>
  )
}

export function Pareto({ rows, inspect, coverage }: ChartProps & { coverage?: number }) {
  const [metric, change] = useState<Axis>('input')
  const [open, expand] = useState(false)
  const [help, toggle] = useState(false)
  const controls = <Pick label="Horizontal axis" options={axes} value={metric} onChange={change} />
  const legend = (
    <div className="legend">
      <span>
        <i />
        Oxen
      </span>
      <span>
        <i className="neutral" />
        Other harnesses
      </span>
      <span>
        <i className="dash" />
        Frontier
      </span>
    </div>
  )
  const explanation = (
    <p className="note">
      Higher pass rates and lower {metricNames[metric].toLowerCase()} are better. A harness reaches
      the frontier when no other harness improves either measure without sacrificing the other.
      {coverage !== undefined &&
        'Both axes use tasks with complete usage. The leaderboard includes every graded task. '}
      Select any point for details.
    </p>
  )
  const axisLabel =
    coverage === undefined
      ? 'Pass rate'
      : 'Pass rate · ' +
        coverage +
        ' ' +
        (coverage === 1 ? 'task' : 'tasks') +
        ' with complete usage'
  const choose = (id: string) => {
    expand(false)
    inspect(id)
  }
  return (
    <section className="card pareto">
      <div className="card-head">
        <h2>
          Pareto frontier
          <button
            className="help-icon"
            aria-label="About the Pareto frontier"
            disabled={!rows.length}
            onClick={() => toggle(true)}
          >
            <Info size={15} />
          </button>
        </h2>
        <div className="controls">
          {controls}
          <button
            className="icon-btn"
            aria-label="Expand chart"
            disabled={!rows.length}
            onClick={() => expand(true)}
          >
            <Maximize2 size={16} />
          </button>
        </div>
      </div>
      {rows.length ? (
        <>
          <div className="chart-axis">{axisLabel}</div>
          <Plot metric={metric} rows={rows} inspect={inspect} />
          {legend}
        </>
      ) : (
        <p className="empty">Waiting for complete usage</p>
      )}
      {open && (
        <Dialog wide title="Pareto frontier" close={() => expand(false)}>
          <div className="pad">
            <div className="split">
              <span>{axisLabel}</span>
              {controls}
            </div>
            <Plot rows={rows} metric={metric} inspect={choose} />
            {legend}
            {explanation}
          </div>
        </Dialog>
      )}
      {help && (
        <Dialog title="Reading the frontier" close={() => toggle(false)}>
          <div className="pad">
            {explanation}
            <p>
              On this setting the frontier includes{' '}
              {frontier(rows, metric)
                .map((r) => harnessName(r.id))
                .join(', ')}
              .
            </p>
          </div>
        </Dialog>
      )}
    </section>
  )
}

export function Leaders({
  rows,
  inspect,
  all,
}: {
  all: () => void
  rows: Ranked[]
  inspect: (id: string) => void
}) {
  const show = rows.filter((r, i) => i < 5 || localNames[r.id])
  return (
    <section className="card leaders">
      <div className="card-head">
        <h2>Leaderboard</h2>
        <button className="link" onClick={all}>
          View all <ArrowRight size={15} />
        </button>
      </div>
      <div className="leader-grid head">
        <span>#</span>
        <span>Harness</span>
        <span>Pass rate</span>
        <span>Cost / trial</span>
      </div>
      {show.map((r) => (
        <button
          className={'leader-grid leader ' + (localNames[r.id] ? 'highlight' : '')}
          onClick={() => inspect(r.id)}
          key={r.id}
        >
          <span>{rows.indexOf(r) + 1}</span>
          <span className="identity">
            <Avatar id={r.id} size={21} />
            {harnessName(r.id)}
          </span>
          <span>
            <b>{percent(r.score)}</b>
          </span>
          <span>{r.cost === null ? '—' : usd(r.cost)}</span>
        </button>
      ))}
    </section>
  )
}
export function Breakdown({
  build,
  suite,
  openTask,
  view,
}: {
  view?: SuiteView
  build: Build
  suite: Suite
  openTask: (id: string, peer: string) => void
}) {
  const [metric, setMetric] = useState<Metric>(view ? 'score' : 'output')
  const [expanded, expand] = useState(false)
  const [comparison, setComparison] = useState('goose')
  const peers = Object.keys(buildLabels).filter((id) => id !== build)
  const options = view
    ? publicNames
    : {
        ...Object.fromEntries(peers.map((id) => [id, name(id)])),
        oxen: localNames.oxen,
        ...publicNames,
      }
  const other = comparison === build ? peers[0] : comparison in options ? comparison : 'goose'
  const { rows, worst } = view
    ? batchBreakdown(view, other, metric)
    : breakdown(other, suite, metric, build)
  const max = metric === 'score' ? 1 : Math.max(...rows.flatMap((t) => [t.a, t.b]))
  const labels: Record<string, string> = {
    'httpx-streaming-json-iteration': 'HTTPX streaming',
    'tomlkit-toml-table-converters': 'TOML conversion',
    'cancel-async-tasks': 'Async cancellation',
    'log-summary-date-ranges': 'Log summary',
    'multi-source-data-merger': 'Data merge',
    'regex-log': 'Regex parsing',
  }
  return (
    <section className="card breakdown">
      <div className="card-head">
        <h2>Task breakdown</h2>
        <div className="controls">
          <Pick
            label="Comparison harness"
            value={other}
            options={options}
            onChange={setComparison}
            icon={<Avatar id={other} size={17} />}
          />
          <Pick
            label="Comparison metric"
            options={metricNames}
            value={metric}
            onChange={setMetric}
          />
        </div>
      </div>
      <div className="legend">
        <span>
          <i />
          {view ? 'Oxen' : name(build)}
        </span>
        <span>
          <i className="peer" />
          {name(other)}
        </span>
      </div>
      {view && rows.length > 6 && (
        <div className="gap-controls split">
          <span>
            {expanded ? rows.length + ' tasks' : 'Largest gaps · 6 of ' + rows.length + ' tasks'}
          </span>
          <button className="link" onClick={() => expand(!expanded)}>
            {expanded ? 'Show fewer' : 'Show all'}
          </button>
        </div>
      )}
      <div className="paired">
        {rows.slice(0, expanded ? undefined : 6).map(({ task, a, b }) => {
          const delta = a - b
          return (
            <button key={task} onClick={() => openTask(task, other)}>
              <span title={title(task)}>{labels[task] ?? title(task)}</span>
              <div className="bars">
                {[a, b].map((n, i) => (
                  <div key={i}>
                    <i style={{ width: (n / max) * 100 + '%' }} />
                    <small>{display(metric, n)}</small>
                  </div>
                ))}
              </div>
              <span
                className={
                  !delta
                    ? ''
                    : (metric === 'score' ? delta < 0 : delta > 0)
                      ? 'negative'
                      : 'positive'
                }
              >
                {delta > 0 ? '+' : ''}
                {metric === 'score'
                  ? (delta * 100).toFixed(1) + ' pp'
                  : b
                    ? ((delta / b) * 100).toFixed(0) + '%'
                    : '—'}
              </span>
              <ChevronRight size={14} />
            </button>
          )
        })}
      </div>
      {!rows.length ? (
        <p className="empty">No measurements for this metric yet.</p>
      ) : worst ? (
        <button className="insight" onClick={() => openTask(worst.task, other)}>
          <span>Largest gap · {labels[worst.task] ?? title(worst.task)}</span>
          <strong>
            {metric === 'score'
              ? (100 * worst.difference).toFixed(1) + ' pp lower'
              : display(metric, worst.difference) +
                ' more' +
                (metric === 'cost' ? ' per trial' : ' ' + metricNames[metric].toLowerCase())}{' '}
            <ArrowRight size={14} />
          </strong>
        </button>
      ) : (
        <p className="insight">Oxen matched or beat {name(other)} on every task for this metric.</p>
      )}
    </section>
  )
}
export function Distribution({ data, drill }: { data: Run[]; drill: (runs: Run[]) => void }) {
  const [metric, setMetric] = useState<Axis>('cost')
  const measured = data.filter(hasUsage)
  const bins = histogram(measured, Math.min(measured.length, 7), (r) => r[metric])
  const max = Math.max(...bins.map((b) => b.items.length))
  return (
    <section className="card distribution">
      <div className="card-head">
        <h2>Trial distribution</h2>
        <Pick label="Distribution metric" options={axes} value={metric} onChange={setMetric} />
      </div>
      {measured.length ? (
        <>
          <div className="muted">{measured.length} runs · Select a bar to inspect traces</div>
          <div className="histogram">
            {bins.map(({ min, max: hi, items: hits }, i) => {
              const count = hits.length
              const misses = hits.filter((r) => !r.score).length
              const label = display(metric, min) + ' – ' + display(metric, hi)
              return (
                <button
                  disabled={!count}
                  key={i}
                  title={label}
                  onClick={() => drill(hits)}
                  aria-label={label + ', ' + count + ' trials, ' + misses + ' failed'}
                >
                  <b>{count}</b>
                  <div style={{ height: (count / max) * 82 + '%' }}>
                    <div style={{ height: (count ? (misses / count) * 100 : 0) + '%' }} />
                  </div>
                </button>
              )
            })}
          </div>
          <div className="ticks">
            {bins.map((b, i) => (
              <span key={i}>{display(metric, b.min)}</span>
            ))}
            {bins.length > 1 && <span>{display(metric, bins.at(-1)!.max)}</span>}
          </div>
          <div className="legend">
            <span>
              <i />
              Passed
            </span>
            <span>
              <i className="loss" />
              Failed
            </span>
          </div>
        </>
      ) : (
        <p className="empty">Waiting for recorded usage</p>
      )}
    </section>
  )
}
