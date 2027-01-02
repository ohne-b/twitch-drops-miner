import { test, expect } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { delayUpdates, savePreference } from './delayedUpdates';
import fixture from './fixture.json' with { type: 'json' };

const headers = { 'X-TDM-Request': '1' };
test.beforeEach(async ({ request }) => {
  expect((await request.post('/__test/reset', { headers, data: {} })).ok()).toBeTruthy();
});

for (const width of [1440, 390, 320]) {
  test(`pause control preserves progress and fits the header at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await page.goto('/');
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
    const card = page.locator('section[aria-labelledby="mining-heading"]');
    const bar = card.getByRole('progressbar');
    const progress = await bar.getAttribute('aria-valuenow');
    const pause = card.getByRole('button', { name: 'Pause mining', exact: true });
    await expect(pause).toBeEnabled();
    const bounds = (await pause.boundingBox())!;
    const cardBounds = (await card.boundingBox())!;
    expect(bounds.x + bounds.width).toBeLessThanOrEqual(cardBounds.x + cardBounds.width);
    await pause.click();
    await expect(card.getByRole('heading', { name: 'Paused', exact: true })).toBeVisible();
    await expect(bar).toHaveAttribute('aria-valuenow', progress!);
    await expect(card.getByText('42 / 60 min', { exact: true })).toBeVisible();
    await expect(page).toHaveTitle('Paused - Drops Miner');
    await page.screenshot({ path: `../artifacts/mining-paused-${width}.png`, fullPage: true });
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await page.reload();
    await expect(card.getByRole('heading', { name: 'Paused', exact: true })).toBeVisible();
    await card.getByRole('button', { name: 'Resume mining', exact: true }).click();
    await expect(card.getByRole('heading', { name: 'Now mining', exact: true })).toBeVisible();
    await page.getByRole('link', { name: 'Settings', exact: true }).click();
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
  });
}

for (const status of [409, 500])
  test(`failed pause saves (${status}) keep mining and the countdown running until retry succeeds`, async ({
    page,
    request,
  }) => {
    await request.post('/api/settings', { headers, data: { show_progress_countdown: true } });
    await page.clock.install();
    await page.goto('/');
    await page.route('**/api/accounts/primary/settings', async (route) => {
      if (route.request().method() === 'POST')
        await route.fulfill({ status, json: { error: 'request_failed' } });
      else await route.continue();
    });
    await page.getByRole('button', { name: 'Pause mining', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Try again', exact: true })).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Now mining', exact: true })).toBeVisible();
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
    expect((await (await request.get('/api/settings')).json()).mining_paused).toBe(false);
    const countdown = page
      .locator('section[aria-labelledby="mining-heading"]')
      .getByText(/~\d+:\d{2}:\d{2} left/);
    const before = await countdown.textContent();
    await page.clock.runFor(5000);
    await expect(countdown).not.toHaveText(before!);
    await page.unroute('**/api/accounts/primary/settings');
    await page.getByRole('button', { name: 'Try again', exact: true }).click();
    await expect(page.getByRole('heading', { name: 'Paused', exact: true })).toBeVisible();
    const frozen = await countdown.textContent();
    await page.clock.runFor(5000);
    await expect(countdown).toHaveText(frozen!);
  });

test('pause freezes the countdown and a quick resume waits for the delayed feed', async ({
  page,
  request,
}) => {
  await request.post('/api/settings', { headers, data: { show_progress_countdown: true } });
  await page.clock.install();
  const updates = await delayUpdates(page, '/');
  const pause = page.getByRole('button', { name: 'Pause mining', exact: true });
  const resume = page.getByRole('button', { name: 'Resume mining', exact: true });
  const countdown = page
    .locator('section[aria-labelledby="mining-heading"]')
    .getByText(/~\d+:\d{2}:\d{2} left/);
  await savePreference(page, () => pause.click());
  await expect(resume).toBeEnabled();
  await expect(page).toHaveTitle('Paused - Drops Miner');
  await expect(
    page.getByRole('region', { name: 'Channels', exact: true }).getByText('Watching'),
  ).toHaveCount(0);
  const frozen = await countdown.innerText();
  await page.clock.runFor(5000);
  await expect(countdown).toHaveText(frozen);

  await savePreference(page, () => resume.click());
  await expect(resume).toBeDisabled();
  await expect(resume).toHaveAttribute('aria-busy', 'true');
  await page.clock.runFor(5000);
  await expect(page).toHaveTitle('Paused - Drops Miner');
  await expect(countdown).toHaveText(frozen);
  updates.release();
  await expect(pause).toBeEnabled();
  await expect(page).toHaveTitle('70% Rust - Drops Miner');
  await page.clock.runFor(5000);
  await expect(countdown).not.toHaveText(frozen);
});

test('an acknowledged resume remains busy while the account feed is paused', async ({
  page,
  request,
}) => {
  await request.post('/api/settings', { headers, data: { mining_paused: true } });
  const updates = await delayUpdates(page, '/');
  const resume = page.getByRole('button', { name: 'Resume mining', exact: true });
  await savePreference(page, () => resume.click());
  await expect.poll(() => updates.pending.length).toBeGreaterThan(0);
  await expect(resume).toHaveAttribute('aria-busy', 'true');
  await expect(resume).toBeDisabled();
  await expect(page).toHaveTitle('Paused - Drops Miner');
  updates.release();
  await expect(page.getByRole('button', { name: 'Pause mining', exact: true })).toBeEnabled();
});

test('resume waits for the worker state without flashing a paused subtitle or idle title', async ({
  page,
  request,
}) => {
  const state = structuredClone(fixture);
  // The settings write can arrive before the worker publishes the resumed snapshot.
  state.settings.mining_paused = false;
  state.mining.state = 'paused';
  state.channels.forEach((channel) => (channel.watching = false));
  const publish = async () =>
    expect(
      (
        await request.post('/__test/event', {
          headers,
          data: { event: 'initial_state', data: state },
        })
      ).ok(),
    ).toBeTruthy();
  await publish();
  await page.goto('/');
  const card = page.locator('section[aria-labelledby="mining-heading"]');
  await expect(card.getByRole('heading', { name: 'Paused', exact: true })).toBeVisible();
  await expect(card.getByText('Paused', { exact: true })).toHaveCount(1);
  const resume = card.getByRole('button', { name: 'Resume mining', exact: true });
  await expect(resume).toBeDisabled();
  await expect(resume).toHaveAttribute('aria-busy', 'true');
  await expect(card.getByText('42 / 60 min', { exact: true })).toBeVisible();
  await expect(page).toHaveTitle('Paused - Drops Miner');

  state.mining.state = 'watching';
  state.channels[0]!.watching = true;
  await publish();
  await expect(card.getByRole('heading', { name: 'Now mining', exact: true })).toBeVisible();
  await expect(card.getByRole('button', { name: 'Pause mining', exact: true })).toBeEnabled();
  await expect(card.getByText('Paused', { exact: true })).toHaveCount(0);
  await expect(card.getByText('42 / 60 min', { exact: true })).toBeVisible();
  await expect(page).toHaveTitle('70% Rust - Drops Miner');
});
