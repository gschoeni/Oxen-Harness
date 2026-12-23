import { readFile, readdir, realpath } from 'node:fs/promises'
import { join, sep } from 'node:path'
import { defineConfig, loadEnv } from 'vite'

// Index only known pilot IDs. Requests can select a trial, never a filesystem path.
async function indexRecordings(root, known) {
  const result = new Map()
  const dirs = async (dir) =>
    (await readdir(dir, { withFileTypes: true })).filter((e) => e.isDirectory())
  for (const job of await dirs(root)) {
    const folder = join(root, job.name)
    for (const trial of await dirs(folder)) {
      if (!known.has(trial.name)) continue
      if (result.has(trial.name)) throw new Error('Duplicate recording for ' + trial.name)
      result.set(trial.name, join(folder, trial.name, 'agent', 'trajectory.json'))
    }
  }
  return result
}

export default defineConfig(({ mode }) => {
  const { OXEN_BENCH_JOBS: jobs } = loadEnv(mode, process.cwd(), 'OXEN_BENCH_')
  function connect({ middlewares }) {
    let index
    middlewares.use('/__oxen/trace', async (req, res) => {
      const reply = (status, data = '') => {
        res.writeHead(status, {
          'Cache-Control': 'no-store',
          'Content-Type': 'application/json',
          'X-Content-Type-Options': 'nosniff',
        })
        res.end(data)
      }
      if (
        req.method !== 'GET' ||
        !['127.0.0.1', '::1', '::ffff:127.0.0.1'].includes(req.socket.remoteAddress) ||
        !/^(127\.0\.0\.1|localhost)(:\d+)?$/.test(req.headers.host ?? '') ||
        req.headers['sec-fetch-site'] !== 'same-origin' ||
        req.headers['x-oxen-bench'] !== 'trace'
      )
        return reply(403)
      try {
        const key = req.url.slice(1)
        const known = new Set(
          Object.keys(
            JSON.parse(await readFile(new URL('./src/snapshot.json', import.meta.url), 'utf8'))
              .traces,
          ),
        )
        if (!known.has(key)) return reply(404)
        if (!jobs) return reply(204)
        if (!index) {
          const root = await realpath(jobs)
          index = { root, files: await indexRecordings(root, known) }
        }
        const file = index.files.get(key)
        if (!file) return reply(204)
        const path = await realpath(file)
        if (!path.startsWith(index.root + sep)) return reply(403)
        reply(200, await readFile(path))
      } catch (error) {
        console.error('Cannot open benchmark recording', error.code ?? error.message)
        reply(500)
      }
    })
  }
  return {
    plugins: [
      { name: 'oxen-local-recordings', configureServer: connect, configurePreviewServer: connect },
    ],
  }
})
