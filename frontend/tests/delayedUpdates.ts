import { expect, type Page } from '@playwright/test';

export async function delayUpdates(page: Page, path = '/?edit=priorities') {
  let upgrades = 0;
  let hold = true;
  const pending: (() => void)[] = [];
  await page.routeWebSocket('**/socket.io/**', (socket) => {
    const server = socket.connectToServer();
    socket.onMessage((message) => {
      if (message === '5' && new URL(socket.url()).searchParams.get('account') === 'primary')
        upgrades++;
      server.send(message);
    });
    server.onMessage((message) => {
      if (hold && message.toString().startsWith('42["state_patch"'))
        pending.push(() => socket.send(message));
      else socket.send(message);
    });
  });
  await page.goto(path);
  await expect.poll(() => upgrades).toBeGreaterThan(0);
  return {
    pending,
    upgrades: () => upgrades,
    release() {
      hold = false;
      for (const deliver of pending) deliver();
    },
  };
}

export async function savePreference(page: Page, change: () => Promise<unknown>, status = 200) {
  const response = page.waitForResponse(
    (response) => response.url().endsWith('/settings') && response.request().method() === 'POST',
  );
  await change();
  expect((await response).status()).toBe(status);
}
