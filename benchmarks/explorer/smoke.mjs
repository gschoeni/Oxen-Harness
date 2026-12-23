import { strict as assert } from 'node:assert'
import test from 'node:test'
import { mkdtemp, mkdir, writeFile, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { chromium } from 'playwright'
import { preview } from 'vite'

test('explore the built app without a network connection', async (t) => {
  const jobs = await mkdtemp(join(tmpdir(), 'oxen-browser-'))
  t.after(() => rm(jobs, { recursive: true, force: true }))
  const { key, raw } = await fixture(jobs)
  process.env.OXEN_BENCH_JOBS = jobs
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
  const navigate = (name) => page.getByRole('link', { name, exact: true }).click()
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
  assert.equal(await page.locator('.run-list a').count(), 437)
  await choose('Harness', 'goose')
  assert.equal(await page.locator('.run-list a').count(), 17)
  assert.match(
    await page.locator('.run-list a').first().getAttribute('href'),
    /^https:\/\/harness-hub-traj-analyser\.hf\.space\/api\/trajectory\?/,
  )
  for (const view of ['Overview', 'Tasks', 'Traces', 'Leaderboard']) {
    await navigate(view)
    await page.locator('nav [aria-current]').filter({ hasText: view }).waitFor()
    assert(await page.evaluate(() => document.body.scrollWidth <= innerWidth), view)
  }
  assert.deepEqual(errors, [])
})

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
