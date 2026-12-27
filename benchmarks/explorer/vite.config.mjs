import { createHash } from 'node:crypto'
import { constants } from 'node:fs'
import { pipeline } from 'node:stream/promises'
import { setTimeout as delay } from 'node:timers/promises'
import { open, readFile, readdir, realpath } from 'node:fs/promises'
import { homedir } from 'node:os'
import { join, sep } from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig, loadEnv } from 'vite'

const harbor = fileURLToPath(new URL('../harbor/', import.meta.url))
const feed = 'oxen-runs.json'
// Task versions may contain dots. Empty segments and path separators are invalid.
const trialKey = /^[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)*$/

function localRequest(req, kind) {
  return (
    req.method === 'GET' &&
    ['127.0.0.1', '::1', '::ffff:127.0.0.1'].includes(req.socket.remoteAddress) &&
    /^(127\.0\.0\.1|localhost)(:\d+)?$/.test(req.headers.host ?? '') &&
    req.headers['sec-fetch-site'] === 'same-origin' &&
    req.headers['x-oxen-bench'] === kind
  )
}

async function entries(dir) {
  try {
    return await readdir(dir, { withFileTypes: true })
  } catch (error) {
    if (error.code === 'ENOENT') return []
    throw error
  }
}

// Build and preview share this boundary. Never copy a whole source object
// into a static asset, even if a newer reporter adds debug fields.
function portableReport({ id, at, kind, comparable, summary, rows, traces, batch }, catalog) {
  let scope
  if (batch) {
    const { attempts, excluded, pending, ungraded } = batch
    if (
      ![1, 3].includes(attempts) ||
      ![excluded, pending, ungraded].every(
        (list) => Array.isArray(list) && list.every((task) => catalog.has(task)),
      )
    )
      throw new Error('Invalid suite metadata')
    scope = { attempts, excluded, pending, ungraded }
  }
  const { scored, passes, ungraded } = summary
  const count = (n) => Number.isSafeInteger(n) && n >= 0
  if (![scored, passes, ungraded].every(count) || passes > scored)
    throw new Error('Invalid Harbor counts')
  const activity = {}
  const trials = rows.map(([key, task, score, input, cached, output]) => {
    const unknownUsage = scope && input === null && cached === null && output === null
    if (
      typeof key !== 'string' ||
      !trialKey.test(key) ||
      typeof task !== 'string' ||
      ![0, 1].includes(score) ||
      (!unknownUsage && (![input, cached, output].every(count) || input < cached))
    )
      throw new Error('Invalid Harbor trial')
    const { steps, checks, rounds, interrupted } = traces[key]
    if (
      !count(rounds) ||
      typeof interrupted !== 'boolean' ||
      checks.length !== 4 ||
      !checks.every((n) => n === null || count(n)) ||
      !steps.every(
        (s) =>
          s.length === 5 &&
          count(s[0]) &&
          count(s[4]) &&
          s.slice(1, 4).every((v) => typeof v === 'string'),
      )
    )
      throw new Error('Invalid Harbor trace')
    activity[key] = { steps, checks, rounds, interrupted }
    return [key, task, score, input, cached, output]
  })
  return {
    id,
    at,
    kind,
    comparable: comparable === true && !scope,
    batch: scope,
    summary: { scored, passes, ungraded },
    rows: trials,
    traces: activity,
  }
}

async function reports(folder, kind, catalog) {
  const pattern = kind === 'eval' ? /^eval-\d+-\d+\.json$/ : /^harbor-[a-f0-9]{20}\.json$/
  const files = (await entries(folder)).filter((f) => f.isFile() && pattern.test(f.name))
  return Promise.all(
    files.map(async (f) => {
      const r = JSON.parse(await readFile(join(folder, f.name), 'utf8'))
      if (r.id + '.json' !== f.name || r.kind !== kind || !Number.isSafeInteger(r.at) || !r.summary)
        throw new Error('Invalid Oxen Bench report ' + f.name)
      return kind === 'harbor' ? portableReport(r, catalog) : r
    }),
  )
}

// Look up just the selected trial. A job can finish after the server starts.
async function recording(roots, key) {
  let found
  for (const root of roots) {
    for (const job of await entries(root)) {
      if (!job.isDirectory()) continue
      const path = join(root, job.name, key, 'agent', 'trajectory.json')
      let file
      try {
        file = await realpath(path)
      } catch (error) {
        if (error.code === 'ENOENT') continue
        throw error
      }
      if (!file.startsWith((await realpath(root)) + sep)) return 403
      if (found && found !== file) throw new Error('Duplicate recording for ' + key)
      found = file
    }
  }
  return found ? readFile(found) : 204
}

// Read an open attempt by inode. A new attempt of the same task cannot
// silently replace the conversation a user is reading.
async function* follow(file, res) {
  try {
    let buffer = Buffer.alloc(65536)
    while (!res.destroyed) {
      const { bytesRead } = await file.read(buffer)
      if (bytesRead) {
        yield buffer.subarray(0, bytesRead)
        buffer = Buffer.alloc(65536)
      } else if (!(await file.stat()).nlink) break
      else await delay(160)
    }
  } finally {
    await file.close()
  }
}

async function streamLive(req, res, jobs, portable, catalog) {
  const finish = (code) => {
    res.writeHead(code, { 'Cache-Control': 'no-store' })
    res.end()
  }
  if (!localRequest(req, 'live')) return finish(403)
  const match = /^\/(harbor-[a-f0-9]{20})\/([\w.-]+)$/.exec(req.url)
  if (!match || !catalog.has(match[2])) return finish(404)
  const [, id, task] = match
  const report = (await portable()).find((r) => r.id === id)
  if (!report?.batch?.pending.includes(task)) return finish(204)
  for (const root of jobs) {
    let file
    try {
      file = await open(
        join(root, '.' + id + '.' + task + '.live'),
        constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK,
      )
    } catch (error) {
      if (error.code === 'ENOENT') continue
      if (error.code === 'ELOOP') return finish(403)
      throw error
    }
    if (!(await file.stat()).isFile()) {
      await file.close()
      return finish(403)
    }
    res.writeHead(200, {
      'Content-Type': 'application/x-ndjson',
      'Cache-Control': 'private, no-store, no-transform',
      'X-Content-Type-Options': 'nosniff',
    })
    res.flushHeaders()
    await pipeline(follow(file, res), res)
    return
  }
  finish(204)
}

export default defineConfig(async ({ mode }) => {
  const snapshot = JSON.parse(
    await readFile(new URL('./src/snapshot.json', import.meta.url), 'utf8'),
  )
  const catalog = new Set(snapshot.catalog.map((t) => t.task))
  const env = loadEnv(mode, process.cwd(), ['OXEN_BENCH_', 'OXEN_HARNESS_DIR'])
  const jobs = [env.OXEN_BENCH_JOBS, join(harbor, 'jobs'), join(harbor, '../../jobs')].filter(
    Boolean,
  )
  const shared = env.OXEN_BENCH_DIR || join(harbor, 'runs')
  const local = join(env.OXEN_HARNESS_DIR || join(homedir(), '.oxen-harness'), 'bench')
  const portable = () => reports(shared, 'harbor', catalog)

  async function connect({ middlewares }) {
    const known = new Set(Object.keys(snapshot.traces))
    middlewares.use('/' + feed, async (req, res) => {
      try {
        const runs = await portable()
        if (localRequest(req, 'runs')) runs.push(...(await reports(local, 'eval')))
        const text = JSON.stringify(runs)
        const etag = '"' + createHash('sha256').update(text).digest('hex') + '"'
        const same = req.headers['if-none-match'] === etag
        res.writeHead(same ? 304 : 200, {
          'Content-Type': 'application/json',
          'Cache-Control': 'private, no-store',
          Vary: 'X-Oxen-Bench',
          ETag: etag,
        })
        res.end(same ? undefined : text)
      } catch (error) {
        console.error('Cannot read Oxen Bench reports', error.code ?? error.name)
        res.writeHead(500).end()
      }
    })
    middlewares.use('/__oxen/live', (req, res) => {
      streamLive(req, res, jobs, portable, catalog).catch((error) => {
        if (res.destroyed) return
        console.error('Cannot stream local trial', error.code ?? error.name)
        if (res.headersSent) res.destroy()
        else {
          res.writeHead(500)
          res.end()
        }
      })
    })
    middlewares.use('/__oxen/trace', async (req, res) => {
      const reply = (status, data = '') => {
        res.writeHead(status, {
          'Cache-Control': 'no-store',
          'Content-Type': 'application/json',
          'X-Content-Type-Options': 'nosniff',
        })
        res.end(data)
      }
      if (!localRequest(req, 'trace')) return reply(403)
      try {
        const key = req.url.slice(1)
        if (!trialKey.test(key)) return reply(404)
        if (!known.has(key) && !(await portable()).some((r) => Object.hasOwn(r.traces, key)))
          return reply(404)
        const data = await recording(jobs, key)
        return typeof data === 'number' ? reply(data) : reply(200, data)
      } catch (error) {
        console.error('Cannot open benchmark recording', error.code ?? error.message)
        reply(500)
      }
    })
  }
  return {
    plugins: [
      {
        name: 'oxen-local-recordings',
        configureServer: connect,
        configurePreviewServer: connect,
        async generateBundle() {
          // Static builds never consult the user's state or raw jobs directory.
          this.emitFile({ type: 'asset', fileName: feed, source: JSON.stringify(await portable()) })
        },
      },
    ],
  }
})
