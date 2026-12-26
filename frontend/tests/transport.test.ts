import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { io } from 'socket.io-client';
import { request } from '../src/shared/lib/api';
import { connectBrowser, connectOverview } from '../src/app/transport';

vi.mock('socket.io-client', () => ({ io: vi.fn() }));
vi.mock('../src/shared/lib/api', () => ({ request: vi.fn() }));

function mockSocket() {
  const handlers = new Map<string, (value?: unknown) => void>();
  const socket = {
    connected: false,
    on: (event: string, handler: (value?: unknown) => void) => handlers.set(event, handler),
    emit: vi.fn(),
    connect: vi.fn(),
    disconnect: vi.fn(),
    removeAllListeners: () => handlers.clear(),
    receive: (event: string, value?: unknown) => handlers.get(event)?.(value),
  };
  vi.mocked(io).mockReturnValueOnce(socket as unknown as ReturnType<typeof io>);
  return socket;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('window', Object.assign(new EventTarget(), { setTimeout }));
  vi.stubGlobal('document', new EventTarget());
  vi.stubGlobal('navigator', { onLine: true });
});

afterEach(() => {
  vi.resetAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it.each(['account', 'overview'])(
  'reconnects the %s after a server disconnect and transient auth check failure',
  async (feed) => {
    const socket = mockSocket();
    vi.mocked(request).mockRejectedValueOnce(new Error('offline'));
    const subscription =
      feed === 'account' ? connectBrowser(vi.fn(), 'primary') : connectOverview(vi.fn(), vi.fn());
    expect(io).toHaveBeenCalledWith({
      autoConnect: false,
      query: { protocol: '2', account: feed === 'account' ? 'primary' : 'overview' },
    });
    socket.receive('disconnect', 'io server disconnect');
    await vi.advanceTimersByTimeAsync(999);
    expect(socket.connect).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(socket.connect).toHaveBeenCalledTimes(2);
    subscription.close();
  },
);

it('bounds a stalled auth check and resets reconnect backoff only on hydration', async () => {
  const socket = mockSocket();
  vi.mocked(request)
    .mockImplementationOnce(
      (_path, _data, _method, signal) =>
        new Promise((_resolve, reject) => {
          signal?.addEventListener('abort', () => reject(signal.reason));
        }),
    )
    .mockResolvedValue({ authenticated: true });
  const subscription = connectOverview(vi.fn(), vi.fn());
  socket.receive('disconnect', 'io server disconnect');
  await vi.advanceTimersByTimeAsync(11_000);
  expect(socket.connect).toHaveBeenCalledTimes(2);
  let attempts = 2;
  for (const delay of [2000, 4000, 8000, 10_000, 10_000]) {
    socket.receive('disconnect', 'io server disconnect');
    await vi.advanceTimersByTimeAsync(delay - 1);
    expect(socket.connect).toHaveBeenCalledTimes(attempts);
    await vi.advanceTimersByTimeAsync(1);
    expect(socket.connect).toHaveBeenCalledTimes(++attempts);
  }
  socket.receive('accounts', { revision: 1 });
  socket.receive('disconnect', 'io server disconnect');
  await vi.advanceTimersByTimeAsync(1000);
  expect(socket.connect).toHaveBeenCalledTimes(attempts + 1);
  subscription.close();
});

it('stops reconnecting when authentication has expired', async () => {
  const socket = mockSocket();
  const expired = vi.fn();
  window.addEventListener('auth-expired', expired);
  vi.mocked(request).mockResolvedValueOnce({ authenticated: false });
  const subscription = connectOverview(vi.fn(), vi.fn());
  socket.receive('disconnect', 'io server disconnect');
  await vi.advanceTimersByTimeAsync(10_000);
  expect(expired).toHaveBeenCalledOnce();
  expect(socket.connect).toHaveBeenCalledOnce();
  subscription.close();
});

it('lets a slow expiry check finish across repeated transport errors', async () => {
  const socket = mockSocket();
  const expired = vi.fn();
  window.addEventListener('auth-expired', expired);
  vi.mocked(request).mockImplementation(
    () => new Promise((resolve) => setTimeout(() => resolve({ authenticated: false }), 6000)),
  );
  const subscription = connectOverview(vi.fn(), vi.fn());
  socket.receive('connect_error');
  await vi.advanceTimersByTimeAsync(5000);
  socket.receive('connect_error');
  await vi.advanceTimersByTimeAsync(1000);
  expect(expired).toHaveBeenCalledOnce();
  expect(request).toHaveBeenCalledOnce();
  subscription.close();
});

it('ignores a late auth response after a newer account snapshot', async () => {
  const socket = mockSocket();
  const expired = vi.fn();
  window.addEventListener('auth-expired', expired);
  let reply!: (value: unknown) => void;
  vi.mocked(request).mockReturnValueOnce(
    new Promise((resolve) => {
      reply = resolve;
    }),
  );
  const subscription = connectBrowser(vi.fn(), 'primary');
  socket.receive('disconnect', 'transport close');
  socket.receive('state_snapshot', { revision: 3 });
  reply({ authenticated: false });
  await vi.advanceTimersByTimeAsync(0);
  expect(expired).not.toHaveBeenCalled();
  subscription.close();
});

it('cancels retries when offline, closed or incompatible', async () => {
  const socket = mockSocket();
  vi.mocked(request).mockResolvedValue({ authenticated: true });
  const receive = vi.fn();
  const subscription = connectBrowser(receive, 'primary');
  socket.receive('disconnect', 'io server disconnect');
  await vi.advanceTimersByTimeAsync(0);
  window.dispatchEvent(new Event('offline'));
  await vi.advanceTimersByTimeAsync(2000);
  expect(socket.connect).toHaveBeenCalledOnce();
  window.dispatchEvent(new Event('online'));
  expect(socket.connect).toHaveBeenCalledTimes(2);
  socket.receive('protocol_mismatch');
  expect(receive).toHaveBeenLastCalledWith({ type: 'incompatible' });
  socket.receive('disconnect', 'io server disconnect');
  window.dispatchEvent(new Event('online'));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(socket.connect).toHaveBeenCalledTimes(2);
  subscription.close();

  const overview = mockSocket();
  const other = connectOverview(vi.fn(), vi.fn());
  overview.receive('disconnect', 'io server disconnect');
  await vi.advanceTimersByTimeAsync(0);
  other.close();
  window.dispatchEvent(new Event('online'));
  await vi.advanceTimersByTimeAsync(10_000);
  expect(overview.connect).toHaveBeenCalledOnce();
});

it('only delivers browser notifications from the overview subscription', () => {
  const notify = vi.fn();
  class Alerts {
    static permission = 'granted';
    constructor(title: string, options: unknown) {
      notify(title, options);
    }
  }
  vi.stubGlobal('Notification', Alerts);
  Object.assign(window, { Notification: Alerts });
  const overview = mockSocket();
  const account = mockSocket();
  const all = connectOverview(vi.fn(), vi.fn());
  const selected = connectBrowser(vi.fn(), 'primary');
  for (const socket of [overview, account])
    socket.receive('notification', { title: 'Claimed', message: 'Hat' });
  expect(notify).toHaveBeenCalledExactlyOnceWith('Claimed', { body: 'Hat' });
  all.close();
  selected.close();
});
