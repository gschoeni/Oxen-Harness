import { useEffect, useRef, type ReactNode } from 'react'
import { ChevronDown, X, ArrowUpRight, ArrowDownRight, Minus } from 'lucide-react'
import { type Run, snapshot, name } from './stats'

export function Avatar({ id, size = 23 }: { id: string; size?: number }) {
  const mark = snapshot.info[id]?.logo
  return (
    <img
      alt=""
      width={size}
      height={size}
      className="avatar"
      src={mark ? `./marks/${mark}` : './oxen.svg'}
    />
  )
}
export function Identity({ id, label }: { id: string; label?: string }) {
  return (
    <span className="identity">
      <Avatar id={id} />
      {label ?? name(id)}
    </span>
  )
}

export function Pick<T extends string>({
  value,
  options,
  onChange,
  label,
  icon,
}: {
  value: T
  options: Record<T, string>
  onChange: (s: T) => void
  label: string
  icon?: ReactNode
}) {
  return (
    <label className="pick">
      {icon}
      <span>{options[value]}</span>
      <ChevronDown size={14} />
      <select aria-label={label} value={value} onChange={(e) => onChange(e.target.value as T)}>
        {Object.entries<string>(options).map(([id, text]) => (
          <option value={id} key={id}>
            {text}
          </option>
        ))}
      </select>
    </label>
  )
}
export function Delta({
  against,
  compare,
  value,
  positive = false,
  suffix = '%',
}: {
  against: string
  compare: () => void
  value: number
  positive?: boolean
  suffix?: string
}) {
  const Icon = value === 0 ? Minus : value > 0 ? ArrowUpRight : ArrowDownRight
  return (
    <button
      onClick={compare}
      title={'Compare Oxen with ' + against}
      aria-label={
        'Compare with ' +
        against +
        ', ' +
        (value === 0
          ? 'unchanged'
          : Math.abs(value).toFixed(1) + suffix + (value > 0 ? ' increase' : ' decrease'))
      }
      className={'delta ' + (!value ? 'equal' : value > 0 === positive ? 'better' : 'worse')}
    >
      <Icon size={14} />
      {Math.abs(value).toFixed(1)}
      {suffix}
    </button>
  )
}
export function Status({ run }: { run: Run }) {
  return (
    <span className={'status ' + (run.score ? 'pass' : 'fail')}>
      <i />
      {run.score ? 'Passed' : 'Failed'}
    </span>
  )
}
export function Dialog({
  title,
  children,
  close,
  wide = false,
  heading,
}: {
  title: string
  children?: ReactNode
  heading?: ReactNode
  close: () => void
  wide?: boolean
}) {
  const ref = useRef<HTMLDialogElement>(null)
  useEffect(() => {
    const el = ref.current!
    el.showModal()
    return () => el.close()
  }, [])
  return (
    <dialog
      ref={ref}
      aria-label={title}
      className={wide ? 'wide' : ''}
      onCancel={(e) => {
        e.preventDefault()
        close()
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) close()
      }}
    >
      <div className="dialog-body">
        <div className="dialog-head">
          {heading ?? <h2>{title}</h2>}
          <button className="icon-btn" onClick={close} aria-label="Close">
            <X />
          </button>
        </div>
        {children}
      </div>
    </dialog>
  )
}
