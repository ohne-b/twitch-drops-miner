import type { Settings, Snapshot, StatePatch } from '../shared/lib/types';

export interface MinerState {
  data: Snapshot | null;
  acknowledged?: { settings: Settings; replaces: Settings['revision'][] };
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
  | { type: 'settings'; settings: Settings; revision?: string };

function published(state: MinerState, data: Snapshot): MinerState {
  // Several saves may finish before the account feed catches up. Keep the latest
  // preferences only while the feed is showing a revision those saves replaced.
  const saved = state.acknowledged;
  const waiting =
    state.data?.instance === data.instance && saved?.replaces.includes(data.settings.revision);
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
    const current = state.data;
    if (!current) return state;
    const saved = state.acknowledged;
    const revision = (saved?.settings ?? current.settings).revision;
    if (revision !== action.revision && revision !== action.settings.revision) return state;
    // The response can advance the editor's revision, but only the account feed
    // can replace the old channels, manual controls and progress on a mode change.
    if (saved || current.settings.mining_mode !== action.settings.mining_mode) {
      return {
        ...state,
        acknowledged: {
          settings: action.settings,
          replaces: [...(saved?.replaces ?? []), revision],
        },
      };
    }
    return { ...state, data: { ...current, settings: action.settings } };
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
