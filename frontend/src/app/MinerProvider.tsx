import { isDesktop } from '../shared/lib/platform';
import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  type ReactNode,
} from 'react';
import { accountRequest } from './accounts';
import type { Snapshot } from '../shared/lib/types';
import { connectBrowser, type Subscription } from './transport';
import { I18n } from '../shared/lib/i18n';
import { useAutosave } from './useAutosave';
import { useProgressCountdown } from './useProgressCountdown';
import { initialState, reducer } from './reducer';

interface MinerContext {
  request: ReturnType<typeof accountRequest>;
  accountId: string | null;
  data: Snapshot | null;
  connected: boolean;
  incompatible: boolean;
  autosave: ReturnType<typeof useAutosave>;
  countdown: ReturnType<typeof useProgressCountdown>;
}

const Context = createContext<MinerContext | null>(null);

export function MinerProvider({
  children,
  accountId,
  available,
}: {
  children: ReactNode;
  accountId: string | null;
  available: boolean;
}) {
  const request = useMemo(() => accountRequest(accountId), [accountId]);
  const [state, dispatch] = useReducer(reducer, initialState);
  const transport = useRef<Subscription | null>(null);
  const autosave = useAutosave(state.data, state.hydrated, request, accountId ?? 'none');
  const live = state.data;
  const data =
    live && live.settings.mining_paused !== autosave.paused
      ? { ...live, settings: { ...live.settings, mining_paused: autosave.paused } }
      : live;
  const countdown = useProgressCountdown(data, state.hydrated);
  useEffect(() => {
    if (state.resync) transport.current?.resync();
  }, [state.resync]);
  useEffect(() => {
    let disposed = false;
    const start = async () => {
      if (!accountId || !available) return;
      const connect = isDesktop()
        ? (await import('../shared/lib/desktop')).connectDesktop
        : connectBrowser;
      if (disposed) return;
      transport.current = connect((action) => {
        if (
          (action.type === 'snapshot' || action.type === 'patch') &&
          action.value.account_id !== accountId
        )
          return;
        dispatch(action);
      }, accountId);
    };
    void start();
    return () => {
      disposed = true;
      transport.current?.close();
      transport.current = null;
    };
  }, [accountId, available]);
  return (
    <Context
      value={{
        request,
        accountId,
        data,
        connected: state.hydrated,
        incompatible: state.incompatible,
        autosave,
        countdown,
      }}
    >
      <I18n>{children}</I18n>
    </Context>
  );
}

export function useMiner() {
  const value = useContext(Context);
  if (!value) throw new Error('Miner provider missing');
  return value;
}
