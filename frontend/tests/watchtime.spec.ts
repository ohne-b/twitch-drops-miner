import { expect, test, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import fixture from './fixture.json' with { type: 'json' };

const headers = { 'X-TDM-Request': '1' };
const northwind = { id: 1, login: 'northwind', name: 'Northwind' };
const harbor = { id: 2, login: 'harbor', name: 'Harbor' };
const pinecrest = { id: 3, login: 'pinecrest', name: 'Pinecrest' };

test.beforeEach(async ({ request }) => {
  expect((await request.post('/__test/reset', { headers, data: {} })).ok()).toBe(true);
});

test('Mining tabs preserve reward progress, filters and a manual timer without saving settings', async ({
  page,
}) => {
  const saves: string[] = [];
  page.on('request', (request) => {
    if (request.method() === 'POST' && request.url().endsWith('/settings'))
      saves.push(request.url());
  });
  // Older webviews support URLSearchParams without its size property.
  await page.addInitScript(() => Reflect.deleteProperty(URLSearchParams.prototype, 'size'));
  await page.goto('/?q=harbor&channels_page=0');
  const views = page.getByRole('navigation', { name: 'Mining views' });
  const watchtime = views.getByRole('link', { name: 'Watchtime' });
  const drops = views.getByRole('link', { name: 'Drops' });
  const card = page.getByRole('region', { name: 'Now mining' });
  const reward = card.getByRole('link', { name: 'Explorer jacket' });
  await expect(reward).toBeVisible();
  await watchtime.press('Enter');
  await expect(page.getByRole('heading', { name: 'Streamers' })).toBeVisible();
  await expect(reward).toBeVisible();
  await expect(page).toHaveTitle('70% Rust - Drops Miner');
  await page.goBack();
  await expect(drops).toHaveAttribute('aria-current', 'page');
  await expect(page.getByRole('searchbox', { name: 'Search channels' })).toHaveValue('harbor');

  await page.getByRole('button', { name: 'Mine channel' }).click();
  await page.getByRole('combobox', { name: 'Twitch channel name or URL' }).fill('extra_streamer');
  await page.getByRole('spinbutton', { name: 'Auto mode after (minutes, optional)' }).fill('15');
  await page.getByRole('button', { name: 'Mine', exact: true }).click();
  const timer = card.getByText(/^Auto mode at /);
  await expect(timer).toBeVisible();
  const expiry = await timer.innerText();
  await watchtime.click();
  await page.reload();
  await expect(watchtime).toHaveAttribute('aria-current', 'page');
  await expect(card.getByText('Watching extra_streamer')).toBeVisible();
  await expect(timer).toHaveText(expiry);
  await page.getByRole('link', { name: 'Edit', exact: true }).click();
  await page.getByRole('link', { name: 'Back to mining' }).click();
  await expect(watchtime).toHaveAttribute('aria-current', 'page');
  await expect(timer).toHaveText(expiry);
  await drops.click();
  await expect(page).toHaveURL(/\/\?q=harbor&channels_page=0$/);
  await expect(timer).toHaveText(expiry);
  expect(saves).toEqual([]);
});

for (const width of [1440, 320]) {
  test(`Drops uses saved streamers while idle without changing modes at ${width}px`, async ({
    page,
    request,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const save = async (data: object) =>
      expect((await request.post('/api/settings', { headers, data })).ok()).toBe(true);
    await save({ streamers_to_watch: [pinecrest, northwind, harbor] });
    await page.goto('/');
    const views = page.getByRole('navigation', { name: 'Mining views' });
    await expect(views.getByRole('link')).toHaveText(['Drops', 'Watchtime']);
    const drops = views.getByRole('link', { name: 'Drops', exact: true });
    await expect(drops).toHaveAttribute('aria-current', 'page');
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
    await save({ games_to_watch: [] });
    const watching = page.getByRole('region', { name: 'Now watching' });
    await expect(watching.getByRole('link')).toHaveText('Northwind');
    await expect(watching.getByText('Watchtime')).toBeVisible();
    await expect(watching.getByRole('progressbar')).toHaveCount(0);
    await expect(drops).toHaveAttribute('aria-current', 'page');
    await expect(page.getByRole('heading', { name: 'Up next' })).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Channels' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Mine channel' })).toBeEnabled();
    await expect(page.locator('#channels-list .row')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Add streamer' })).toHaveCount(0);
    await save({ streamers_to_watch: [harbor, northwind] });
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    );
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await save({ games_to_watch: fixture.settings.games_to_watch });
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
    await expect(page.getByRole('button', { name: 'Watch harbor', exact: true })).toBeVisible();
    expect(await (await request.get('/api/settings')).json()).toMatchObject({
      mining_mode: 'drops',
      watchtime_fallback: true,
      streamers_to_watch: [harbor, northwind],
    });
  });

  test(`idle watching can be disabled independently of Watchtime at ${width}px`, async ({
    page,
    request,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const settings = async () => (await request.get('/api/settings')).json();
    const streamers = [harbor, northwind];
    expect(
      (
        await request.post('/api/settings', {
          headers,
          data: { games_to_watch: [], streamers_to_watch: streamers },
        })
      ).ok(),
    ).toBe(true);
    await page.goto('/');
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
    await page.getByRole('link', { name: 'Edit', exact: true }).click();
    const name = 'Watch saved streamers when idle';
    const control = page.getByRole('checkbox', { name });
    const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
    await expect(mode).toHaveValue('drops');
    await expect(mode.getByRole('option')).toHaveText(['Drops', 'Watchtime']);
    await expect(control).toBeChecked();
    await page.getByRole('button', { name: name + ' help' }).click();
    await expect(page.getByRole('note', { name: name + ' help' })).toContainText('Watchtime list');
    await page.keyboard.press('Escape');
    await control.press('Space');
    await expect.poll(settings).toMatchObject({
      mining_mode: 'drops',
      watchtime_fallback: false,
      streamers_to_watch: streamers,
    });
    await page.reload();
    await expect(control).not.toBeChecked();
    await page.getByRole('link', { name: 'Back to mining' }).click();
    await expect(page).toHaveTitle('Idle - Drops Miner');
    const views = page.getByRole('navigation', { name: 'Mining views' });
    const watchtime = views.getByRole('link', { name: 'Watchtime' });
    await watchtime.click();
    await expect(page.getByText(/Idle watching is off/)).toBeVisible();
    await expect(page).toHaveTitle('Idle - Drops Miner');
    const edit = page.getByRole('link', { name: 'Edit', exact: true });
    await edit.click();
    await mode.selectOption('watchtime');
    await expect(control).toBeDisabled();
    await expect.poll(settings).toMatchObject({
      mining_mode: 'watchtime',
      watchtime_fallback: false,
      streamers_to_watch: streamers,
    });
    await page.getByRole('link', { name: 'Back to mining' }).click();
    await expect(watchtime).toHaveAttribute('aria-current', 'page');
    await expect(edit).toBeFocused();
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
    await views.getByRole('link', { name: 'Drops' }).click();
    await expect(page.getByText('This account is set to Watchtime only.')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Mine channel' })).toHaveCount(0);
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
    await page.getByRole('link', { name: 'Mining preferences' }).click();
    await mode.selectOption('drops');
    await expect(control).not.toBeChecked();
    await control.check();
    await expect.poll(settings).toMatchObject({ mining_mode: 'drops', watchtime_fallback: true });
    await page.getByRole('link', { name: 'Back to mining' }).click();
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
  });

  test(`Watchtime saves ranked live and offline streamers and preserves Drops at ${width}px`, async ({
    page,
    request,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    const preferences = {
      mining_priority_mode: 'smart',
      reward_target: { campaign_id: 'campaign-1', drop_id: 'reward-2' },
    };
    expect((await request.post('/api/settings', { headers, data: preferences })).ok()).toBe(true);
    await page.route('**/api/accounts/primary/channels/search', (route) => {
      const { search } = route.request().postDataJSON();
      const json = [northwind, harbor, pinecrest]
        .filter((streamer) => streamer.login.startsWith(search))
        .map((streamer) => ({
          ...streamer,
          avatar_url: null,
          online: streamer !== pinecrest,
          game: streamer !== pinecrest ? 'Rust' : null,
        }));
      return route.fulfill({ json });
    });
    await page.goto('/');
    const views = page.getByRole('navigation', { name: 'Mining views' });
    const drops = views.getByRole('link', { name: 'Drops', exact: true });
    const watchtime = views.getByRole('link', { name: 'Watchtime', exact: true });
    const add = page.getByRole('button', { name: 'Add streamer', exact: true });
    const picker = page.getByRole('dialog', { name: 'Add streamer' });
    const input = picker.getByRole('combobox');
    const list = page.getByRole('list', { name: 'Streamer priorities' });
    const watching = page.getByRole('region', { name: 'Now watching' }).getByRole('link');
    const settings = async () => (await request.get('/api/settings')).json();
    await expect(drops).toHaveAttribute('aria-current', 'page');
    if (width === 320) {
      expect((await views.boundingBox())!.height).toBeLessThanOrEqual(36);
      for (const link of [drops, watchtime]) {
        expect(
          await link.evaluate((element) => {
            const box = element.getBoundingClientRect();
            const x = box.left + box.width / 2;
            const middle = box.top + box.height / 2;
            return [-21, 21].every(
              (offset) => document.elementFromPoint(x, middle + offset) === element,
            );
          }),
        ).toBe(true);
      }
    }
    await page.getByRole('button', { name: 'Watch harbor', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Return to Auto Mode' })).toBeVisible();
    await watchtime.click();
    await expect(watchtime).toHaveAttribute('aria-current', 'page');
    await expect(page.getByText('No streamers added yet.')).toBeVisible();
    await expect(page.getByRole('heading', { name: 'Up next' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Return to Auto Mode' })).toBeVisible();
    expect((await settings()).mining_mode).toBe('drops');
    const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
    await page.getByRole('link', { name: 'Edit', exact: true }).click();
    await mode.selectOption('watchtime');
    await expect
      .poll(settings)
      .toMatchObject({ mining_mode: 'watchtime', watchtime_fallback: true });
    await page.getByRole('link', { name: 'Back to mining' }).click();
    await expect(page.getByText('Add a streamer to start watching')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Return to Auto Mode' })).toHaveCount(0);
    await expect(page.getByRole('progressbar')).toHaveCount(0);
    await add.click();
    await expect(input).toBeFocused();
    await expect(picker.getByRole('spinbutton')).toHaveCount(0);
    await input.fill('https://www.twitch.tv/pinecrest/');
    await expect(picker.getByRole('option')).toContainText('Offline');
    await input.press('Enter');
    await expect(picker).toBeHidden();
    await expect(page.getByText('Waiting for a streamer to go live')).toBeVisible();
    await expect(page).toHaveTitle('Idle - Drops Miner');
    for (const streamer of [northwind, harbor]) {
      await add.click();
      await input.fill(streamer.login.slice(0, 4));
      const option = picker.getByRole('option').filter({ hasText: streamer.name });
      if (streamer === northwind) {
        await expect(option).toBeVisible();
        await input.press('Enter');
        await expect(picker.getByRole('alert')).toHaveText('Choose a streamer from the results.');
        await expect(list.getByRole('listitem')).toHaveCount(1);
      }
      await option.click();
      await expect(picker).toBeHidden();
    }
    await expect(watching).toHaveText('Northwind');
    await expect(watching).toHaveAttribute('href', 'https://www.twitch.tv/northwind');
    await expect
      .poll(async () => (await settings()).streamers_to_watch)
      .toEqual([pinecrest, northwind, harbor]);
    await list.getByRole('button', { name: 'Reorder Harbor' }).press('ArrowUp');
    await expect(watching).toHaveText('Harbor');
    await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
    const pause = page.getByRole('button', { name: 'Pause mining', exact: true });
    await expect(pause).toBeEnabled();
    await page.reload();
    await expect(watching).toHaveText('Harbor');
    await expect(list.getByRole('listitem')).toContainText(['Pinecrest', 'Harbor', 'Northwind']);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    );
    expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
    await pause.click();
    await expect(page).toHaveTitle('Paused - Drops Miner');
    await page.getByRole('button', { name: 'Resume mining', exact: true }).click();
    await expect(watching).toHaveText('Harbor');
    await list.getByRole('button', { name: 'Remove Harbor' }).click();
    await expect(watching).toHaveText('Northwind');
    await drops.click();
    await expect(watching).toHaveText('Northwind');
    await page.getByRole('link', { name: 'Mining preferences' }).click();
    await mode.selectOption('drops');
    await expect.poll(settings).toMatchObject({ mining_mode: 'drops', watchtime_fallback: true });
    await page.getByRole('link', { name: 'Back to mining' }).click();
    await expect(page.getByRole('heading', { name: 'Up next' })).toBeVisible();
    await expect(page.getByRole('button', { name: 'Return to Auto Mode' })).toHaveCount(0);
    await expect(page).toHaveTitle('70% Rust - Drops Miner');
    await expect(page.locator('#up-next-drop-campaign-1-reward-2')).toHaveAccessibleName(
      /Targeted reward/,
    );
    expect(await settings()).toMatchObject({
      ...preferences,
      mining_mode: 'drops',
      games_to_watch: fixture.settings.games_to_watch,
      streamers_to_watch: [pinecrest, northwind],
    });
  });
}

async function delayUpdates(page: Page, path = '/?edit=priorities') {
  let upgraded = false;
  let hold = true;
  const pending: (() => void)[] = [];
  await page.routeWebSocket('**/socket.io/**', (socket) => {
    const server = socket.connectToServer();
    socket.onMessage((message) => {
      if (message === '5' && new URL(socket.url()).searchParams.get('account') === 'primary')
        upgraded = true;
      server.send(message);
    });
    server.onMessage((message) => {
      if (hold && message.toString().startsWith('42["state_patch"'))
        pending.push(() => socket.send(message));
      else socket.send(message);
    });
  });
  await page.goto(path);
  await expect.poll(() => upgraded).toBe(true);
  return {
    pending,
    release() {
      hold = false;
      for (const deliver of pending) deliver();
    },
  };
}

async function savePreference(page: Page, change: () => Promise<unknown>, status = 200) {
  const response = page.waitForResponse(
    (response) => response.url().endsWith('/settings') && response.request().method() === 'POST',
  );
  await change();
  expect((await response).status()).toBe(status);
}

test('a saved mode stays selected while account updates are delayed', async ({ page }) => {
  const updates = await delayUpdates(page);
  const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
  await savePreference(page, () => mode.selectOption('watchtime'));
  await expect.poll(() => updates.pending.length).toBeGreaterThan(0);
  await expect(mode).toHaveValue('watchtime');
  await expect(
    page.getByRole('checkbox', { name: 'Watch saved streamers when idle' }),
  ).toBeDisabled();
  await savePreference(page, () =>
    page.getByRole('checkbox', { name: 'Automatically claim drops' }).uncheck(),
  );
  await page.getByRole('link', { name: 'Back to mining' }).click();
  await expect(page.getByRole('region', { name: 'Now mining' })).toBeVisible();
  updates.release();
  await expect(page.getByText('This account is set to Watchtime only.')).toBeVisible();
  await page.getByRole('link', { name: 'Mining preferences' }).click();
  await expect(mode).toHaveValue('watchtime');
  await expect(page.getByRole('checkbox', { name: 'Automatically claim drops' })).not.toBeChecked();
});

test('a successful mode retry uses the latest revision before the feed catches up', async ({
  page,
  request,
}) => {
  const updates = await delayUpdates(page);
  const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
  expect(
    (await request.post('/api/settings', { headers, data: { skip_insufficient_time: true } })).ok(),
  ).toBe(true);
  await savePreference(page, () => mode.selectOption('watchtime'), 409);
  await savePreference(page, () =>
    page.getByRole('button', { name: 'Try again', exact: true }).click(),
  );
  await expect(
    page.getByRole('checkbox', { name: 'Skip drops with insufficient time' }),
  ).toBeChecked();
  await expect(mode).toHaveValue('watchtime');
  await savePreference(page, () =>
    page.getByRole('checkbox', { name: 'Automatically claim drops' }).uncheck(),
  );
  updates.release();
  await expect(mode).toHaveValue('watchtime');
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('older preference updates cannot undo the latest mode save', async ({ page }) => {
  const updates = await delayUpdates(page);
  const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
  const claim = page.getByRole('checkbox', { name: 'Automatically claim drops' });
  await savePreference(page, () =>
    page.getByRole('checkbox', { name: 'Watch saved streamers when idle' }).uncheck(),
  );
  await expect.poll(() => updates.pending.length).toBeGreaterThan(0);
  await savePreference(page, () => claim.uncheck());
  await savePreference(page, () => mode.selectOption('watchtime'));
  updates.pending.shift()!();
  await savePreference(page, () =>
    page.getByRole('checkbox', { name: 'Skip drops with insufficient time' }).check(),
  );
  await expect(mode).toHaveValue('watchtime');
  await expect(claim).not.toBeChecked();
  updates.release();
});

test('a mode update leaves the open streamer picker and focus intact', async ({ page }) => {
  const updates = await delayUpdates(page, '/?tab=watchtime&edit=priorities');
  const mode = page.getByRole('combobox', { name: 'Mining mode', exact: true });
  await savePreference(page, () => mode.selectOption('watchtime'));
  await page.getByRole('link', { name: 'Back to mining' }).click();
  await expect(page.getByRole('link', { name: 'Edit', exact: true })).toBeFocused();
  await page.getByRole('button', { name: 'Add streamer' }).click();
  const input = page.getByRole('dialog', { name: 'Add streamer' }).getByRole('combobox');
  await input.fill('harbor');
  updates.release();
  await expect(page.getByRole('region', { name: 'Now watching' })).toBeVisible();
  await expect(input).toHaveValue('harbor');
  await expect(input).toBeFocused();
});

async function rejectManualSelection(page: Page) {
  await page.route('**/api/accounts/primary/channels/select', (route) =>
    route.fulfill({ status: 503, json: { detail: 'unavailable' } }),
  );
  await page.goto('/');
  await page.getByRole('button', { name: 'Watch harbor', exact: true }).click();
  const error = page.getByRole('alert').filter({ hasText: 'Request failed' });
  await expect(error).toBeVisible();
  const views = page.getByRole('navigation', { name: 'Mining views' });
  await views.getByRole('link', { name: 'Watchtime' }).click();
  await expect(error).toBeVisible();
  return { error, views };
}

test('a confirmed mode change clears manual channel errors on both tabs', async ({
  page,
  request,
}) => {
  const { error, views } = await rejectManualSelection(page);
  const save = async (mining_mode: string) =>
    expect((await request.post('/api/settings', { headers, data: { mining_mode } })).ok()).toBe(
      true,
    );
  await save('watchtime');
  await expect(page.getByRole('region', { name: 'Now watching' })).toBeVisible();
  await expect(error).toHaveCount(0);
  await save('drops');
  await views.getByRole('link', { name: 'Drops' }).click();
  await expect(page.getByRole('region', { name: 'Now mining' })).toBeVisible();
  await expect(error).toHaveCount(0);
});

test('a mode round trip during disconnect clears obsolete manual errors', async ({
  page,
  request,
}) => {
  const { error } = await rejectManualSelection(page);
  const add = page.getByRole('button', { name: 'Add streamer' });
  await page.context().setOffline(true);
  await expect(add).toBeDisabled();
  for (const mining_mode of ['watchtime', 'drops']) {
    expect((await request.post('/api/settings', { headers, data: { mining_mode } })).ok()).toBe(
      true,
    );
  }
  await page.context().setOffline(false);
  await expect(add).toBeEnabled();
  await expect(page.getByRole('region', { name: 'Now mining' })).toBeVisible();
  await expect(error).toHaveCount(0);
});

test('dragged streamer priorities survive a save conflict and retry', async ({ page, request }) => {
  const saved = async () => (await (await request.get('/api/settings')).json()).streamers_to_watch;
  expect(
    (
      await request.post('/api/settings', {
        headers,
        data: { mining_mode: 'watchtime', streamers_to_watch: [northwind, harbor] },
      })
    ).ok(),
  ).toBe(true);
  await page.goto('/?tab=watchtime');
  await expect(page).toHaveTitle('Watching Northwind - Drops Miner');
  await page.route('**/api/accounts/primary/settings', (route) =>
    route.fulfill({ status: 409, json: { detail: 'settings_conflict' } }),
  );
  const list = page.getByRole('list', { name: 'Streamer priorities' });
  const handle = list.getByRole('button', { name: 'Reorder Northwind' });
  await handle.dragTo(list.locator('[data-streamer="harbor"]'));
  const retry = page.getByRole('button', { name: 'Try again', exact: true });
  await expect(retry).toBeVisible();
  await expect(list.getByRole('listitem')).toContainText(['Harbor', 'Northwind']);
  await expect(page).toHaveTitle('Watching Northwind - Drops Miner');
  expect(await saved()).toEqual([northwind, harbor]);
  await page.unroute('**/api/accounts/primary/settings');
  await retry.click();
  await expect(page).toHaveTitle('Watching Harbor - Drops Miner');
  expect(await saved()).toEqual([harbor, northwind]);
});
