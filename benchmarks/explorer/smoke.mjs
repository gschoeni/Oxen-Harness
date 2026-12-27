import { strict as assert } from 'node:assert'
import { execFileSync } from 'node:child_process'
import test from 'node:test'
import {
  appendFile,
  symlink,
  mkdtemp,
  mkdir,
  writeFile,
  readFile,
  readdir,
  rm,
} from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright'
import { build, preview } from 'vite'

test('explore the built app without a network connection', async (t) => {
  const jobs = await mkdtemp(join(tmpdir(), 'oxen-browser-'))
  t.after(() => rm(jobs, { recursive: true, force: true }))
  const { key, raw } = await fixture(jobs)
  process.env.OXEN_BENCH_JOBS = jobs
  process.env.OXEN_BENCH_DIR = join(jobs, 'reports')
  process.env.OXEN_HARNESS_DIR = join(jobs, 'state')
  const server = await preview({ preview: { host: '127.0.0.1', port: 0 } })
  t.after(() => server.close())
  const browser = await chromium.launch()
  t.after(() => browser.close())
  const page = await browser.newPage()
  page.setDefaultTimeout(3000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('response', (r) => {
    if (r.status() >= 400) errors.push(r.url())
  })
  const url = server.resolvedUrls.local[0]
  await page.route('**/*', (route) =>
    route.request().url().startsWith(url) ? route.continue() : route.abort(),
  )
  const privateUrl = url + '__oxen/trace/' + key
  assert.equal((await fetch(privateUrl)).status, 403)
  const headers = { 'X-Oxen-Bench': 'trace', 'Sec-Fetch-Site': 'same-origin' }
  const recording = await fetch(privateUrl, { headers })
  assert.equal(recording.status, 200)
  assert.equal(recording.headers.get('cache-control'), 'no-store')
  assert.deepEqual(await recording.json(), raw)
  assert.equal((await fetch(privateUrl + '-unknown', { headers })).status, 404)
  await page.goto(url)
  const button = (name) => page.getByRole('button', { name, exact: true })
  const navigate = async (name) => {
    await page.getByRole('link', { name, exact: true }).click()
    await page.locator('nav [aria-current="page"]').filter({ hasText: name }).waitFor()
  }
  const choose = (name, value) =>
    page.getByRole('combobox', { name, exact: true }).selectOption(value)
  const close = () => page.keyboard.press('Escape')
  const dialog = page.getByRole('dialog')
  await page.locator('.point.ox').waitFor()
  await page.getByRole('link', { name: 'Oxen Bench', exact: true }).waitFor()
  const brand = await page.evaluate(async () => {
    await document.fonts.ready
    const mascot = document.querySelector('.brand img')
    const avatar = document.querySelector('.leader.highlight img')
    const brandLink = document.querySelector('.brand')
    await Promise.all([mascot.decode(), avatar.decode()])
    return {
      sameMark:
        mascot.src === avatar.src && mascot.src === document.querySelector('link[rel=icon]').href,
      mascotOnly: brandLink.childElementCount === 1 && !brandLink.textContent.trim(),
      heading:
        [...document.fonts].some(
          (face) => face.family.includes('BW Seido Raw') && face.status === 'loaded',
        ) && getComputedStyle(document.querySelector('h1')).fontFamily.includes('BW Seido Raw'),
      highlightedName: getComputedStyle(document.querySelector('.leader.highlight .identity'))
        .color,
      accent: getComputedStyle(document.querySelector('nav [aria-current]')).color,
    }
  })
  assert.deepEqual(brand, {
    sameMark: true,
    mascotOnly: true,
    heading: true,
    highlightedName: 'rgb(113, 42, 204)',
    accent: 'rgb(141, 52, 255)',
  })
  const run = page.getByRole('combobox', { name: 'Oxen run' })
  assert.equal(await run.inputValue(), 'repeat')
  await button('Run history').click()
  await dialog.getByText('17/18 passed', { exact: true }).waitFor()
  await dialog.getByRole('button', { name: /Latest run.*91.7%.*\$0.0526/ }).waitFor()
  await dialog.getByText('13/14 passed', { exact: true }).waitFor()
  await close()
  await page.locator('.delta').nth(1).click()
  await dialog.getByText('$0.0439', { exact: true }).waitFor()
  await dialog.getByText('17/18', { exact: true }).waitFor()
  await close()
  await choose('Comparison harness', 'candidate')
  await choose('Comparison metric', 'cost')
  await page.locator('.paired button').first().click()
  assert.deepEqual(await dialog.locator('.compare-detail button .identity').allTextContents(), [
    'Oxen',
    'Oxen previous',
  ])
  assert.equal(await dialog.locator('.run-list button').count(), 3)
  await close()
  await choose('Oxen run', 'candidate')
  const selection = (name) => page.getByRole('combobox', { name, exact: true }).inputValue()
  assert.equal(await selection('Comparison metric'), 'cost')
  assert.equal(await selection('Comparison harness'), 'repeat')
  await choose('Comparison harness', 'goose')
  await page.locator('.delta').nth(1).click()
  await dialog.getByText('$0.1316', { exact: true }).waitFor()
  await close()
  await choose('Comparison metric', 'score')
  await page.getByRole('button', { name: /Largest gap · HTTPX/ }).click()
  await dialog.getByRole('heading', { name: 'Streaming JSON in HTTPX' }).waitFor()
  await dialog.locator('.run-list button').first().click()
  await dialog.getByText(/105\/108 new checks/).waitFor()
  await dialog
    .locator('.verdict')
    .getByText(/left the response open/)
    .waitFor()
  await dialog.getByText('Summary only', { exact: true }).waitFor()
  await dialog.locator('input[type=file]').setInputFiles({
    name: 'trajectory.json',
    mimeType: 'application/json',
    buffer: Buffer.from(JSON.stringify(raw)),
  })
  await dialog
    .getByRole('alert')
    .filter({ hasText: /does not match/ })
    .waitFor()
  assert.equal(await dialog.getByText('Recorded task').count(), 0)
  await button('Tool calls').click()
  const firstCall = dialog.locator('.timeline button').first()
  await firstCall.focus()
  await page.keyboard.press('ArrowRight')
  assert.equal(
    await dialog.locator('.timeline button:focus').getAttribute('aria-label'),
    'Go to tool call 2',
  )
  await page.keyboard.press('Tab')
  assert.equal(await dialog.locator('button:focus').innerText(), 'All')
  await button('Issues').click()
  await dialog.locator('.tool-explorer summary').first().click()
  await dialog.locator('details[open]').waitFor()
  await close()
  await choose('Horizontal axis', 'cost')
  await button('Expand chart').click()
  await dialog.locator('.point.ox').click()
  await dialog.getByText('Task results').waitFor()
  await close()
  await page.locator('.histogram button:enabled').first().click()
  assert.equal(await dialog.locator('.run-list button').count(), 10)
  await close()
  await button('View all').click()
  assert.equal(await run.inputValue(), 'candidate')
  const exportLink = page.getByLabel('Export leaderboard CSV')
  assert.equal(await exportLink.getAttribute('download'), 'oxen-bench-previous-all.csv')
  await choose('Oxen run', 'repeat')
  assert.equal(await exportLink.getAttribute('download'), 'oxen-bench-latest-all.csv')
  await page.locator('.data-row.highlight').getByText('Oxen', { exact: true }).waitFor()
  await button('Public board').click()
  assert.equal(await run.count(), 0)
  assert.equal(await page.locator('.data-row').count(), 25)
  assert.equal(await page.locator('.data-row.highlight').count(), 0)
  const exporting = page.waitForEvent('download')
  await page.getByLabel('Export leaderboard CSV').click()
  assert.equal((await exporting).suggestedFilename(), 'oxen-bench-public.csv')
  await page.setViewportSize({ width: 375, height: 812 })
  await navigate('Tasks')
  assert.equal(await run.inputValue(), 'repeat')
  assert.equal(
    await page.locator('.task-card .status').filter({ hasText: '/ 3 passed' }).count(),
    6,
  )
  await button('Full catalog').click()
  assert.equal(await page.locator('.task-card').count(), 195)
  await button('Light suite').click()
  assert.equal(await page.locator('.task-card').count(), 137)
  await navigate('Traces')
  await choose('Build', 'repeat')
  assert.equal(await page.locator('.run-list button').count(), 18)
  await choose('Build', 'all')
  await page.getByRole('button', { name: /ZXY2Tyr/ }).click()
  await dialog.getByText('Recorded task', { exact: true }).waitFor()
  await dialog.getByText('Here is my answer.').waitFor()
  await button('Run details').click()
  await dialog.locator('.verdict').getByText(/Trio/).waitFor()
  await button('Hide details').click()
  await dialog.locator('.call-group > summary').first().click()
  await dialog.locator('.calls summary').first().click()
  await dialog.getByText('fixture result 1', { exact: true }).waitFor()
  await dialog.getByRole('button', { name: 'Step JSON' }).first().click()
  await dialog.getByText('Full trace', { exact: true }).click()
  const download = page.waitForEvent('download')
  await button('Download JSON').click()
  assert.deepEqual(JSON.parse(await readFile(await (await download).path(), 'utf8')), raw)
  await button('Tool calls').click()
  await dialog.getByPlaceholder('Search calls').fill('fixture result 14 ')
  assert((await dialog.locator('.tool-explorer .calls summary').count()) > 0)
  await dialog.getByPlaceholder('Search calls').fill('fixture result 147')
  assert.equal(await dialog.locator('.tool-explorer .calls summary').count(), 1)
  await dialog.locator('.tool-explorer .calls summary').click()
  await button('Step JSON').click()
  await dialog.getByPlaceholder('Find in JSON').fill('fixture result 147')
  assert.equal(await dialog.locator('.json-view mark').innerText(), 'fixture result 147')
  await button('Tool calls').click()
  assert.equal(await dialog.getByPlaceholder('Search calls').inputValue(), 'fixture result 147')
  await dialog.locator('.tool-explorer details[open]').getByText('fixture result 147').waitFor()
  assert(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth))
  assert.equal(page.url(), url + '#traces/' + key)
  await page.reload()
  await dialog.getByText('Recorded task', { exact: true }).waitFor()
  await button('Close').click()
  assert.equal(page.url(), url + '#traces')
  await page.getByRole('button', { name: /297 tool calls/ }).click()
  await button('Tool calls').click()
  await dialog.locator('.timeline button').first().focus()
  await page.keyboard.press('End')
  assert.equal(
    await dialog.locator('.timeline button:focus').getAttribute('aria-label'),
    'Go to tool call 297',
  )
  await page.keyboard.press('ArrowLeft')
  assert.equal(
    await dialog.locator('.timeline button:focus').getAttribute('aria-label'),
    'Go to tool call 296',
  )
  await page.keyboard.press('Tab')
  assert.equal(await dialog.locator('button:focus').innerText(), 'All')
  assert(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth))
  await close()
  await button('Failed').click()
  await choose('Build', 'candidate')
  assert.equal(await page.locator('.run-list button').count(), 1)
  await button('Public archive').click()
  assert.equal(await page.locator('.run-list a').count(), 450)
  await choose('Harness', 'goose')
  assert.equal(await page.locator('.run-list a').count(), 18)
  assert.match(
    await page.locator('.run-list a').first().getAttribute('href'),
    /^https:\/\/harness-hub-traj-analyser\.hf\.space\/api\/trajectory\?/,
  )
  for (const view of ['Overview', 'Tasks', 'Traces', 'Leaderboard']) {
    await navigate(view)
    await page.locator('nav [aria-current]').filter({ hasText: view }).waitFor()
    assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth), view)
  }
  await navigate('Overview')
  await page.reload()
  await page.locator('.leader.highlight').waitFor()
  const fresh = await finishRun(jobs)
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await page
    .locator('.metrics strong')
    .filter({ hasText: /^100[.]0%/ })
    .waitFor()
  assert.equal(await run.inputValue(), fresh)
  await button('Run history').click()
  await dialog.getByText('Editing', { exact: true }).waitFor()
  await dialog.getByText('1/2 passed', { exact: true }).waitFor()
  await close()
  await page.goto(url + '#traces/regex-log__fresh')
  await dialog.getByText('Private fixture', { exact: true }).waitFor()
  await close()
  const publicFeed = await (await fetch(url + 'oxen-runs.json')).text()
  assert.equal(JSON.parse(publicFeed).length, 1)
  assert(!publicFeed.includes('Private fixture'))
  assert(!publicFeed.includes('private-model'))
  const bundle = await build({ logLevel: 'silent', build: { write: false } })
  const asset = bundle.output.find((file) => file.fileName === 'oxen-runs.json')
  assert.deepEqual(JSON.parse(asset.source), JSON.parse(publicFeed))
  await page.clock.install()
  await page.reload()
  await navigate('Overview')
  await page
    .locator('.metrics strong')
    .filter({ hasText: /^100[.]0%/ })
    .waitFor()
  assert.equal(await run.inputValue(), fresh)
  await navigate('Results')
  await page.getByText('No suite results yet').waitFor()
  const batch = JSON.parse(publicFeed)[0]
  batch.id = 'harbor-56780000000000000000'
  batch.rows = [['abs-stepped-slices__demo', 'deep-swe/abs-stepped-slices', 0, null, null, null]]
  batch.summary = { scored: 1, passes: 0, ungraded: 1 }
  batch.traces = { 'abs-stepped-slices__demo': Object.values(batch.traces)[0] }
  batch.traces['abs-stepped-slices__demo'].interrupted = true
  batch.comparable = false
  batch.batch = {
    attempts: 1,
    excluded: ['dna-insert'],
    pending: ['abs-module-cache-flags'],
    ungraded: ['adaptive-rejection-sampler'],
  }
  await writeFile(join(process.env.OXEN_BENCH_DIR, batch.id + '.json'), JSON.stringify(batch))
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await page.getByText('1 of 194 eligible tasks graded').waitFor()
  await page
    .locator('.suite-item')
    .getByText(/1 interrupted/)
    .waitFor()
  const csv = decodeURIComponent(
    await page.getByRole('link', { name: 'Export results CSV' }).getAttribute('href'),
  )
  assert.match(csv, /deep-swe,abs-stepped-slices,Failed,1,0,1,$/m)
  await page.getByText(/Cost and output cover 0 of 1/).waitFor()
  assert.deepEqual(await page.locator('.metrics strong').allInnerTexts(), [
    '0 / 1',
    '0.0%',
    '—',
    '—',
  ])
  await button('Compare harnesses').click()
  assert.equal(await page.locator('.comparison-line').count(), 26)
  await button('Task results').click()
  await page.getByRole('button', { name: /Abs stepped slices/i }).click()
  await dialog.getByText('Summary only', { exact: true }).waitFor()
  await close()
  assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth))
  await choose('Result status', 'Ungraded')
  assert.equal(await page.locator('.suite-item').count(), 1)
  const dotted = 'install-windows-3.11__sample'
  batch.rows.push([dotted, 'terminal-bench-2.1/install-windows-3.11', 1, 12, 3, 5])
  batch.traces[dotted] = Object.values(batch.traces)[0]
  batch.summary = { scored: 2, passes: 1, ungraded: 1 }
  await writeFile(join(process.env.OXEN_BENCH_DIR, batch.id + '.json'), JSON.stringify(batch))
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await page.getByText('2 of 194 eligible tasks graded').waitFor()
  assert.equal((await fetch(url + '__oxen/trace/' + dotted, { headers })).status, 204)
  assert.equal((await fetch(url + '__oxen/trace/a..b', { headers })).status, 404)
  await navigate('Overview')
  await page.locator('.metrics').getByText('1 / 2', { exact: true }).waitFor()
  assert.equal(await run.inputValue(), batch.id)
  await page.locator('.leader.highlight').getByText('50.0%').waitFor()
  await page.locator('.point.ox').click()
  await dialog.getByText('Task results').waitFor()
  assert.equal(await dialog.locator('.task-link').count(), 1)
  await dialog
    .locator('.task-link')
    .getByText(/1\/1 passed/)
    .waitFor()
  await close()
  await choose('Comparison metric', 'score')
  assert.equal(await page.locator('.paired button').count(), 2)
  await page
    .locator('.paired button')
    .filter({ hasText: /Abs stepped slices/ })
    .click()
  await dialog.locator('.run-list button').first().waitFor()
  await close()
  await navigate('Tasks')
  await page.getByPlaceholder('Search tasks').fill('abs-stepped')
  await page.locator('.task-card').getByText('0 / 1 passed').waitFor()
  await page.locator('.task-card').click()
  await dialog.locator('.run-list button').first().waitFor()
  await close()
  await navigate('Traces')
  assert.equal(await page.locator('.run-list button').count(), 2)
  await navigate('Leaderboard')
  await page.locator('.data-row.highlight').getByText('50.0%').waitFor()
  await page.locator('.data-row.highlight').click()
  assert.equal(await dialog.locator('.task-link').count(), 2)
  await close()
  await button('Public board').click()
  assert.equal(await page.locator('.data-row.highlight').count(), 0)
  await navigate('Overview')
  const addAttempt = async (key, score) => {
    batch.rows.push([key, 'deep-swe/abs-stepped-slices', score, 60, 10, 7])
    batch.traces[key] = { ...batch.traces[dotted], interrupted: false }
    batch.batch.attempts = 3
    batch.summary.scored++
    batch.summary.passes += score
    batch.at += 1000
    await writeFile(join(process.env.OXEN_BENCH_DIR, batch.id + '.json'), JSON.stringify(batch))
    await page.clock.fastForward(15000)
  }
  await addAttempt('abs-stepped-slices__next', 1)
  await page.locator('.metrics').getByText('2 / 3', { exact: true }).waitFor()
  await page.locator('.leader.highlight').getByText('75.0%').waitFor()
  await page
    .locator('.coverage-link')
    .getByText(/2 of 194 tasks.*3 of 582 trials/)
    .waitFor()
  assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth))
  await navigate('Leaderboard')
  await addAttempt('abs-stepped-slices__last', 0)
  await page.locator('.data-row.highlight').getByText('66.7%').waitFor()
  const matched = decodeURIComponent(await exportLink.getAttribute('href'))
  assert.match(matched, /,Oxen,0[.]6666[0-9]+,,4/)
  await choose('Oxen run', 'repeat')
  await navigate('Overview')
  await page.locator('.delta').first().waitFor()
  assert.equal(await run.inputValue(), 'repeat')
  await choose('Oxen run', batch.id)
  await page.locator('.metrics').getByText('2 / 4', { exact: true }).waitFor()
  await choose('Benchmark suite', 'deep-swe')
  await page.locator('.metrics').getByText('1 / 3', { exact: true }).waitFor()
  await page.getByText('Waiting for complete usage').first().waitFor()
  assert(!/NaN|Infinity/.test(await page.locator('body').innerText()))
  await navigate('Tasks')
  await page.getByPlaceholder('Search tasks').fill('abs-stepped')
  await page.locator('.task-card').getByText('1 / 3 passed').waitFor()
  const newer = {
    ...batch,
    id: 'harbor-56780000000000000001',
    at: batch.at + 60000,
    summary: { scored: 0, passes: 0, ungraded: 0 },
    rows: [],
    traces: {},
    batch: { ...batch.batch, ungraded: [], pending: ['abs-stepped-slices'] },
  }
  const publish = async () => {
    await writeFile(join(process.env.OXEN_BENCH_DIR, newer.id + '.json'), JSON.stringify(newer))
    await page.clock.fastForward(15000)
  }
  await publish()
  await page.locator('.task-card').getByText('In progress').waitFor()
  assert.equal(await run.inputValue(), newer.id)
  await navigate('Overview')
  await page.getByText('Waiting for the first grade.').waitFor()
  await navigate('Traces')
  await page.locator('.badge').filter({ hasText: /^0$/ }).waitFor()
  await page.setViewportSize({ width: 1280, height: 800 })
  const liveUrl = url + '__oxen/live/' + newer.id + '/abs-stepped-slices'
  const liveHeaders = { ...headers, 'X-Oxen-Bench': 'live' }
  const file = join(jobs, '.' + newer.id + '.abs-stepped-slices.live')
  assert.equal((await fetch(liveUrl)).status, 403)
  assert.equal((await fetch(liveUrl + '/more', { headers: liveHeaders })).status, 404)
  assert.equal((await fetch(liveUrl, { headers: liveHeaders })).status, 204)
  await symlink(join(process.env.OXEN_BENCH_DIR, newer.id + '.json'), file)
  assert.equal((await fetch(liveUrl, { headers: liveHeaders })).status, 403)
  await rm(file)
  const lines = (...events) => events.map((e) => JSON.stringify(e) + '\n').join('')
  await writeFile(
    file,
    lines(
      { type: 'task', attempt: 1, started: Date.now(), text: 'Private synthetic brief' },
      { type: 'turn' },
      { type: 'text', text: 'I am reading' },
    ),
  )
  await navigate('Live')
  await page.getByText('Private synthetic brief').waitFor()
  await page.getByText('I am reading', { exact: true }).waitFor()
  await appendFile(
    file,
    lines(
      { type: 'text', text: ' the recipe.' },
      { type: 'call', id: 'cook', name: 'read_file', args: '{"path":"recipe.txt"}' },
      { type: 'end', status: 200 },
    ),
  )
  await page.getByText('I am reading the recipe.').waitFor()
  await page.getByText('1 step · 1 tool call').waitFor()
  await page.locator('.live-chat summary').filter({ hasText: 'recipe.txt' }).click()
  await appendFile(
    file,
    lines(
      { type: 'result', id: 'cook', text: 'Private ingredient' },
      { type: 'turn' },
      { type: 'text', text: 'Almost done.' },
    ),
  )
  await page.getByText('Private ingredient').waitFor()
  await page.getByText('Almost done.').waitFor()
  for (let i = 1; i <= 6; i++) {
    await appendFile(
      file,
      lines(
        {
          type: 'call',
          id: String(i),
          name: 'read_file',
          args: JSON.stringify({ path: 'notes-' + i }),
        },
        { type: 'end', status: 200 },
        { type: 'result', id: String(i), text: 'ok' },
        { type: 'turn' },
      ),
    )
  }
  await button('Show 3 earlier calls').click()
  await page.getByText('notes-1', { exact: true }).waitFor()
  await button('Show latest 3 calls').click()
  assert.equal(await page.getByText('notes-1', { exact: true }).count(), 0)
  const history = page.getByRole('region', { name: 'Chat history' })
  await appendFile(file, lines({ type: 'text', text: '\n\nMore detail.'.repeat(55) }))
  await page.getByText('More detail.').last().waitFor()
  await button('Jump to latest').click()
  const atBottom = () =>
    history.evaluate((el) => el.scrollHeight - el.clientHeight - el.scrollTop < 2)
  assert(await atBottom())
  await button('View task').click()
  await appendFile(file, lines({ type: 'text', text: '\n\nAfter scrolling.' }))
  await page.getByText('After scrolling.').waitFor()
  assert.equal(await history.evaluate((el) => el.scrollTop), 0)
  await button('Jump to latest').click()
  assert(await atBottom())
  const second = join(jobs, '.' + newer.id + '.abs-module-cache-flags.live')
  await writeFile(
    second,
    lines({ type: 'task', text: 'Second worker', attempt: 1, started: Date.now() }),
  )
  newer.batch.pending.push('abs-module-cache-flags')
  await publish()
  await page.locator('.live-list a').filter({ hasText: 'module cache' }).click()
  await page.getByText('Second worker').waitFor()
  assert.equal(await page.getByText('Private synthetic brief').count(), 0)
  await page.setViewportSize({ width: 390, height: 800 })
  await choose('Running task', '#live/' + newer.id + '/abs-stepped-slices')
  await page.getByText('Private synthetic brief').waitFor()
  assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth))
  await rm(second)
  assert.equal(
    (await (await fetch(url + 'oxen-runs.json')).text()).includes('Private ingredient'),
    false,
  )
  await rm(file)
  await page.getByText('Waiting for the grade…').waitFor()
  const key2 = 'abs-stepped-slices__fresh'
  newer.rows.push([key2, 'deep-swe/abs-stepped-slices', 1, 60, 10, 7])
  newer.traces[key2] = { ...batch.traces[dotted], interrupted: false }
  newer.summary = { scored: 1, passes: 1, ungraded: 0 }
  newer.batch.pending = []
  await publish()
  await page.getByText('Trial passed').waitFor()
  await button('Open full trace').click()
  await dialog.getByText('Summary only', { exact: true }).waitFor()
  await close()
  await navigate('Traces')
  await page.locator('.run-list button').first().waitFor()
  assert.equal(await page.locator('.run-list button').count(), 1)
  await choose('Build', batch.id)
  await navigate('Overview')
  await page.locator('.metrics').getByText('1 / 3', { exact: true }).waitFor()
  newer.at += 60000
  const refreshed = page.waitForResponse(
    (response) => response.url().endsWith('/oxen-runs.json') && response.status() === 200,
  )
  await publish()
  await refreshed
  await button('Run history').click()
  await dialog.getByText('1/1 passed', { exact: true }).waitFor()
  await close()
  assert.equal(await run.inputValue(), batch.id)
  assert.deepEqual(errors, [])
})

async function finishRun(jobs) {
  const folder = join(jobs, 'finished')
  const finished_at = '2027-01-01T12:00:00Z'
  const csv = await readFile('../harbor/repeat.csv', 'utf8')
  const tasks = new Set(
    csv
      .trim()
      .split('\n')
      .slice(1)
      .map((s) => s.split(',')[2]),
  )
  for (const task_name of tasks) {
    const trial_name = task_name.split('/')[1] + '__fresh'
    const dir = join(folder, trial_name)
    await mkdir(join(dir, 'agent'), { recursive: true })
    await writeFile(
      join(dir, 'result.json'),
      JSON.stringify({
        finished_at,
        task_name,
        trial_name,
        reward_valid: true,
        agent_info: { name: 'oxen-harness', model_info: { name: 'deepseek-v4-1-flash' } },
        agent_result: {
          n_input_tokens: 12,
          n_cache_tokens: 3,
          n_output_tokens: 5,
          metadata: { reasoning_effort: 'low' },
        },
        verifier_result: { rewards: { reward: 1 } },
      }),
    )
    await writeFile(
      join(dir, 'agent', 'trajectory.json'),
      JSON.stringify({
        schema_version: 'ATIF-v1.6',
        steps: [{ step_id: 1, source: 'user', message: 'Private fixture' }],
        final_metrics: {
          total_prompt_tokens: 12,
          total_cached_tokens: 3,
          total_completion_tokens: 5,
        },
      }),
    )
  }
  await writeFile(join(folder, 'result.json'), JSON.stringify({ finished_at }))
  execFileSync('python3', ['../harbor/report.py', folder], { stdio: 'pipe' })
  const state = join(process.env.OXEN_HARNESS_DIR, 'bench')
  await mkdir(state, { recursive: true })
  await writeFile(
    join(state, 'eval-123-1.json'),
    JSON.stringify({
      kind: 'eval',
      id: 'eval-123-1',
      at: Date.parse(finished_at),
      suite: 'editing-v1',
      model: 'private-model',
      summary: { attempts: 2, passed: 1, tasks: 1, estimated_usd: null },
    }),
  )
  const [file] = await readdir(process.env.OXEN_BENCH_DIR)
  // Unknown fields from other tools or a newer reporter must stay out of the build.
  const path = join(process.env.OXEN_BENCH_DIR, file)
  const report = JSON.parse(await readFile(path, 'utf8'))
  report.debug = 'Private fixture'
  report.rows[0].push('Private fixture')
  report.summary.message = 'Private fixture'
  report.traces['regex-log__fresh'].recording = 'Private fixture'
  await writeFile(path, JSON.stringify(report))
  return file.slice(0, -5)
}

// Synthetic content mirrors the public call index without reading anyone's recordings.
async function fixture(jobs) {
  const key = 'httpx-streaming-json-iteration__ZXY2Tyr'
  const { traces } = JSON.parse(await readFile('src/snapshot.json', 'utf8'))
  const dir = join(jobs, 'sample', key, 'agent')
  await mkdir(dir, { recursive: true })
  const steps = [
    { step_id: 1, source: 'system', message: 'System prompt' },
    { step_id: 2, source: 'user', message: 'Recorded task' },
  ]
  for (const [i, [step_id, function_name]] of traces[key].steps.entries()) {
    if (steps.at(-1).step_id !== step_id)
      steps.push({
        source: 'agent',
        message: '',
        step_id,
        tool_calls: [],
        observation: { results: [] },
      })
    const id = 'tool-' + i
    steps.at(-1).tool_calls.push({
      tool_call_id: id,
      function_name,
      arguments: { value: 'fixture input ' + (i + 1) },
    })
    steps
      .at(-1)
      .observation.results.push({ source_call_id: id, content: 'fixture result ' + (i + 1) })
  }
  steps.push({ step_id: 177, source: 'agent', message: 'Here is my **answer**.' })
  const raw = {
    schema_version: 'ATIF-v1.6',
    steps,
    final_metrics: {
      total_prompt_tokens: 14108364,
      total_cached_tokens: 13971200,
      total_completion_tokens: 234398,
    },
  }
  await writeFile(join(dir, 'trajectory.json'), JSON.stringify(raw))
  return { key, raw }
}
