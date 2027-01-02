import type { SettingsUpdate, Snapshot, StatePatch } from '../shared/lib/types';

export interface MinerState {
  data: Snapshot | null;
  acknowledged?: SettingsUpdate;
  hydrated: boolean;
  incompatible: boolean;
  resync: boolean;
}
export const initialState: MinerState = {
  data: null,
  hydrated: false,
  incompatible: false,
  resync: false,
};
export type StateAction =
  | { type: 'snapshot'; value: Snapshot }
  | { type: 'patch'; value: StatePatch }
  | { type: 'disconnect' }
  | { type: 'incompatible' }
  | { type: 'settings'; value: SettingsUpdate };

function published(state: MinerState, data: Snapshot): MinerState {
  const saved = state.acknowledged;
  const waiting = saved?.instance === data.instance && saved.revision > data.revision;
  return {
    data,
    acknowledged: waiting ? saved : undefined,
    hydrated: true,
    incompatible: false,
    resync: false,
  };
}

export function reducer(state: MinerState, action: StateAction): MinerState {
  if (action.type === 'disconnect') return { ...state, hydrated: false };
  if (action.type === 'incompatible') return { ...state, hydrated: false, incompatible: true };
  if (action.type === 'settings') {
    // A save can arrive before its account publication, even after a conflict
    // retry. Advance the editor only. The feed owns the live mode and watch.
    const saved = action.value;
    if (
      saved.instance !== state.data?.instance ||
      !Number.isSafeInteger(saved.revision) ||
      saved.revision <= (state.acknowledged ?? state.data).revision
    )
      return state;
    return { ...state, acknowledged: saved };
  }
  const value = action.value;
  if (value.protocol !== 2) return { ...state, hydrated: false, incompatible: true };
  if (!value.instance || !Number.isSafeInteger(value.revision) || value.revision < 1)
    return { ...state, hydrated: false, resync: true };
  if (action.type === 'snapshot') {
    if (state.data?.instance === value.instance && value.revision < state.data.revision)
      return state;
    return published(state, action.value);
  }
  const current = state.data;
  if (current?.instance === value.instance && value.revision <= current.revision) return state;
  if (
    !state.hydrated ||
    !current ||
    value.instance !== current.instance ||
    action.value.base_revision !== current.revision
  )
    return { ...state, hydrated: false, resync: true };
  return published(state, { ...current, ...action.value.changes, revision: value.revision });
}
