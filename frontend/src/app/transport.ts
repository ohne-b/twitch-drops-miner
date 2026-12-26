import { io, type Socket } from 'socket.io-client';
import type { AuthStatus, ServerEvents } from '../shared/lib/types';
import { request } from '../shared/lib/api';
import type { AccountsOverview } from './accounts';
import type { StateAction } from './reducer';
import { onBrowserResume } from './browserResume';

export interface Subscription {
  resync(): void;
  close(): void;
}

interface BrowserEvents extends ServerEvents {
  accounts: (value: AccountsOverview) => void;
}

type Feed =
  | { kind: 'account'; account: string; receive: (action: StateAction) => void }
  | {
      kind: 'overview';
      receive: (value: AccountsOverview) => void;
      disconnected: (failed: boolean) => void;
    };

export function connectBrowser(
  receive: (action: StateAction) => void,
  account: string,
): Subscription {
  return connectSocket({ kind: 'account', account, receive });
}

export function connectOverview(
  receive: (value: AccountsOverview) => void,
  disconnected: (failed: boolean) => void,
): Subscription {
  return connectSocket({ kind: 'overview', receive, disconnected });
}

function connectSocket(feed: Feed): Subscription {
  const account = feed.kind === 'overview' ? 'overview' : feed.account;
  const socket: Socket<BrowserEvents, { state_resync: () => void }> = io({
    autoConnect: false,
    query: { protocol: '2', account },
  });
  let incompatible = false;
  let reconnectTimer: number | undefined;
  let failures = 0;
  let authCheck: AbortController | undefined;

  const cancelRecovery = () => {
    clearTimeout(reconnectTimer);
    authCheck?.abort();
    authCheck = undefined;
  };
  const hydrated = () => {
    cancelRecovery();
    failures = 0;
  };
  const disconnected = (failed = false) => {
    if (feed.kind === 'overview') feed.disconnected(failed);
    else feed.receive({ type: 'disconnect' });
  };
  const online = () => {
    cancelRecovery();
    if (!incompatible && navigator.onLine) socket.connect();
  };
  const checkAuth = async (reconnect: boolean) => {
    // Transport retries can fail faster than the status endpoint responds. Let the
    // current check finish unless the server explicitly requested a new connection.
    if (authCheck && !reconnect) return;
    cancelRecovery();
    if (incompatible || !navigator.onLine) return;
    const check = new AbortController();
    authCheck = check;
    const timeout = window.setTimeout(() => check.abort(), 10_000);
    const auth = await request<AuthStatus>('/api/auth/status', undefined, 'GET', check.signal)
      .catch(() => null)
      .finally(() => clearTimeout(timeout));
    // A timeout is retryable. Teardown or a newer connection supersedes this check.
    if (authCheck !== check) return;
    authCheck = undefined;
    if (auth && !auth.authenticated) {
      window.dispatchEvent(new Event('auth-expired'));
      return;
    }
    if (auth && feed.kind === 'account') window.dispatchEvent(new Event('auth-updated'));
    // Socket.IO retries transport failures itself. A server disconnect needs an explicit
    // reconnect, even when the status request also hit a temporary network failure.
    if (reconnect && navigator.onLine && !socket.connected) {
      reconnectTimer = window.setTimeout(
        online,
        Math.min(1000 * 2 ** Math.min(failures++, 4), 10_000),
      );
    }
  };

  if (feed.kind === 'overview') {
    socket.on('accounts', (value) => {
      hydrated();
      feed.receive(value);
    });
    socket.on('notification', (value) => {
      if ('Notification' in window && Notification.permission === 'granted')
        new Notification(value.title, { body: value.message });
    });
  } else {
    const mismatch = () => {
      incompatible = true;
      cancelRecovery();
      feed.receive({ type: 'incompatible' });
    };
    socket.on('state_snapshot', (value) => {
      hydrated();
      feed.receive({ type: 'snapshot', value });
    });
    socket.on('state_patch', (value) => feed.receive({ type: 'patch', value }));
    socket.on('protocol_mismatch', mismatch);
    socket.on('initial_state', mismatch);
  }
  socket.on('disconnect', (reason) => {
    disconnected();
    if (reason !== 'io client disconnect') void checkAuth(reason === 'io server disconnect');
  });
  socket.on('connect_error', () => {
    disconnected(true);
    void checkAuth(false);
  });

  const offline = () => {
    cancelRecovery();
    socket.disconnect();
    disconnected();
  };
  window.addEventListener('offline', offline);
  window.addEventListener('online', online);
  const stopResume = onBrowserResume((restored) => {
    if (incompatible || !navigator.onLine) return;
    if (!restored && socket.connected) {
      socket.emit('state_resync');
      return;
    }
    offline();
    online();
  });
  socket.connect();
  return {
    resync: () => socket.emit('state_resync'),
    close: () => {
      cancelRecovery();
      stopResume();
      window.removeEventListener('offline', offline);
      window.removeEventListener('online', online);
      socket.removeAllListeners();
      socket.disconnect();
    },
  };
}
