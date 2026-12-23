import { strict as assert } from 'node:assert'
import test from 'node:test'
import { chromium } from 'playwright'
import { preview } from 'vite'

test('explore the built app without a network connection', async (t) => {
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
  await page.locator('.delta').nth(1).click()
  await dialog.getByText('$0.1316', { exact: true }).waitFor()
  await close()
  await choose('Comparison metric', 'score')
  await page.getByRole('button', { name: /Largest gap · HTTPX/ }).click()
  await dialog.getByRole('heading', { name: 'Streaming JSON in HTTPX' }).waitFor()
  await dialog.locator('.run-list button').first().click()
  await dialog.getByText(/105\/108 new checks/).waitFor()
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
  await dialog.locator('summary').first().click()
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
  await button('Public board').click()
  assert.equal(await page.locator('.data-row').count(), 25)
  assert.equal(await page.locator('.data-row.highlight').count(), 0)
  const exporting = page.waitForEvent('download')
  await page.getByLabel('Export leaderboard CSV').click()
  assert.equal((await exporting).suggestedFilename(), 'oxen-bench-public.csv')
  await page.setViewportSize({ width: 375, height: 812 })
  await navigate('Tasks')
  await button('Full catalog').click()
  assert.equal(await page.locator('.task-card').count(), 195)
  await button('Light suite').click()
  assert.equal(await page.locator('.task-card').count(), 137)
  await navigate('Traces')
  await page.getByRole('button', { name: /297 tool calls/ }).click()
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
