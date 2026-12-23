import { memo } from 'react'

// Cross sections of the same continuous surface keep the weave intact at the peaks.
const cols = 154,
  rows = 44
function vertex(i: number, j: number) {
  const z = j / rows,
    x = (i / cols) * 1000 - 56 + z * 90
  const hill = (p: number, d: number, w: number, h: number) =>
    Math.exp(-((x - p) ** 2 / (w * w) + (d - z) ** 2 / (h * h)))
  const height =
    118 * hill(650 + 44 * z, 0.38, 104, 0.28) +
    76 * hill(409 - 95 * z, 0.68, 97, 0.37) +
    93 * hill(930 - 90 * z, 0.72, 110, 0.28) +
    55 * hill(428, 0.15, 81, 0.3) +
    44 * hill(182, 0.5, 86, 0.36)
  const y = 116 + z * 99 - height + 10 * Math.sin(x / 49 + z * 6) + 7 * Math.cos(x / 82 - z * 5)
  return [x, y].map((v) => v.toFixed(1)).join(',')
}
const grid = Array.from({ length: rows + 1 }, (_, j) =>
  Array.from({ length: cols + 1 }, (_, i) => vertex(i, j)),
)

export const Terrain = memo(function Terrain() {
  return (
    <svg className="terrain" viewBox="0 0 920 212" aria-hidden="true" preserveAspectRatio="none">
      <defs>
        <linearGradient id="altitude" x1="0" y1="0" x2="0" y2="1">
          <stop stopColor="var(--color-brand-purple-alt)" />
          <stop offset="1" stopColor="var(--color-surface-page)" />
        </linearGradient>
        <linearGradient id="ridge" gradientUnits="userSpaceOnUse" x1="140" x2="920">
          <stop stopColor="var(--color-brand-peach)" />
          <stop offset=".32" stopColor="var(--color-brand-pink)" />
          <stop offset=".58" stopColor="var(--color-brand-violet)" />
          <stop offset="1" stopColor="var(--color-brand-purple)" />
        </linearGradient>
        <pattern id="dots" width="14" height="14" patternUnits="userSpaceOnUse">
          <circle cx="2" cy="1.5" r=".8" fill="var(--purple-300)" opacity=".4" />
        </pattern>
      </defs>
      <rect width="100%" height="100%" fill="url(#dots)" />
      <g stroke="var(--color-brand-purple)" strokeWidth="1" opacity=".6">
        {[
          [312, 60],
          [489, 39],
          [769, 53],
          [192, 97],
          [557, 76],
          [840, 22],
        ].map(([x, y]) => (
          <path key={x} d={`M${x - 3} ${y}h6m-3 -3v6`} />
        ))}
      </g>
      {grid.slice(1).map((front, i) => (
        <g key={i}>
          <path
            d={`M${grid[i].join('L')} L${front.slice().reverse().join('L')}Z`}
            fill="url(#altitude)"
          />
          <path
            d={'M' + grid[i].join('L') + front.map((p, k) => 'M' + grid[i][k] + 'L' + p).join('')}
            fill="none"
            stroke="url(#ridge)"
            strokeWidth={0.72}
            opacity={0.81 - i * 0.006}
          />
        </g>
      ))}
    </svg>
  )
})
