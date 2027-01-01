import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import { mdiPlus, mdiPlayCircleOutline, mdiReload } from '@mdi/js';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import type { ChannelSearchResult, Streamer } from '../../shared/lib/types';
import { IconButton, Input, Notice, useAction } from '../../shared/ui';
import SearchPicker from '../../shared/ui/SearchPicker';
import { useDirectorySearch } from './useDirectorySearch';
import { useAnchoredPopover } from '../../shared/ui/AnchoredPopover';

export default function ChannelPicker({
  open,
  onOpenChange,
  action,
  onAdd,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
} & (
  | { action: ReturnType<typeof useAction>; onAdd?: never }
  | { action?: never; onAdd: (streamer: Streamer) => string | undefined }
)) {
  const { data, connected, request } = useMiner();
  const t = useT();
  const form = useRef<HTMLFormElement>(null);
  const opening = useRef(0);
  const [channel, setChannel] = useState('');
  const [minutes, setMinutes] = useState('');
  const [selectionError, setSelectionError] = useState<string>();
  const close = useCallback(() => onOpenChange(false), [onOpenChange]);
  const query = channel
    .trim()
    .replace(/^https?:\/\/(?:www\.|m\.)?twitch\.tv\/([a-z0-9_]{1,25})\/?$/i, '$1')
    .replace(/^@/, '');
  const directory = useDirectorySearch<ChannelSearchResult>(
    '/api/channels/search',
    query.length <= 100 ? query : '',
    connected && open,
    data?.login.user_id,
  );
  const label = t(onAdd ? 'add_streamer' : 'gui.channels.mine_channel');
  const busy = !!action && (action.busy || !!data?.manual_mode.pending_channel);
  const disabled = !connected || !data?.login.user_id || busy;
  const error = action ? action.error || data?.manual_mode.error : selectionError;

  const { id, trigger, popup, native } = useAnchoredPopover(open, close, {
    maxWidth: 360,
    maxHeight: 420,
    flipBelow: 240,
  });
  useLayoutEffect(() => {
    opening.current++;
    if (open) popup.current?.querySelector('input')?.focus({ preventScroll: true });
  }, [open, popup]);

  async function select(value: string) {
    if (disabled || !value.trim() || !form.current?.reportValidity()) return;
    const started = opening.current;
    if (onAdd) {
      // Only a directory result supplies the Twitch ID needed for a saved priority.
      if (directory.loading || directory.error) return;
      const match = directory.items.find((item) => item.login === value.toLowerCase());
      if (!match) {
        if (!directory.complete || directory.items.length) setSelectionError(t('choose_streamer'));
        return;
      }
      const { id, login, name } = match;
      const error = onAdd({ id, login, name });
      setSelectionError(error);
      if (error) return;
      setChannel('');
    } else {
      // Keep focus reachable while the submitted inputs are disabled.
      popup.current?.focus({ preventScroll: true });
      const accepted = await action.run(() =>
        request('/api/channels/select', {
          channel: value,
          duration_minutes: minutes ? Number(minutes) : null,
        }),
      );
      if (!accepted) return;
    }
    if (started !== opening.current || !popup.current) return;
    if (popup.current.contains(document.activeElement))
      trigger.current?.focus({ preventScroll: true });
    close();
  }

  return (
    <>
      <IconButton
        ref={trigger}
        path={mdiPlus}
        label={label}
        disabled={!!onAdd && disabled}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => onOpenChange(!open)}
      />
      <div
        ref={popup}
        id={id}
        role="dialog"
        tabIndex={-1}
        aria-label={label}
        popover={native ? 'manual' : undefined}
        hidden={!open}
        className="channel-picker panel fixed inset-auto z-50 m-0 flex flex-col overflow-hidden shadow-lg"
      >
        {open && (
          <form
            ref={form}
            className="flex min-h-0 flex-col gap-3 overflow-y-auto p-3"
            onSubmit={(event) => {
              event.preventDefault();
              void select(onAdd ? query : channel);
            }}
          >
            <SearchPicker
              inline
              label={t('gui.channels.channel_input')}
              actionLabel={t(onAdd ? 'add' : 'mine')}
              actionIcon={onAdd ? mdiPlus : mdiPlayCircleOutline}
              submit
              busy={busy}
              roundImages
              maxLength={256}
              value={channel}
              onChange={(value) => {
                setChannel(value);
                setSelectionError(undefined);
              }}
              disabled={disabled}
              options={directory.items.map((item) => ({
                id: item.login,
                name: item.name,
                image: item.avatar_url,
                description: `@${item.login}, ${t(item.online ? 'gui.channels.live' : 'gui.channels.offline')}${item.online && item.game ? `, ${item.game}` : ''}`,
              }))}
              onSelect={(item) => {
                setChannel(item.id);
                void select(item.id);
              }}
              onResolve={() => void select(onAdd ? query : channel)}
              loading={directory.loading}
              ready={directory.complete || directory.loading}
            >
              {directory.loading && (
                <p role="status" className="muted px-3 py-2">
                  {t('loading')}
                </p>
              )}
              {directory.complete && !directory.error && !directory.items.length && (
                <p role="status" className="muted px-3 py-2">
                  {t(onAdd ? 'gui.channels.not_found' : 'gui.channels.search_empty')}
                </p>
              )}
              {directory.error && (
                <div
                  role="status"
                  className="flex items-center gap-2 px-3 py-2 text-[13px] text-muted"
                >
                  <span>{t(onAdd ? 'streamer_search_failed' : 'gui.channels.search_failed')}</span>
                  <IconButton path={mdiReload} label={t('retry')} onClick={directory.retry} />
                </div>
              )}
            </SearchPicker>
            {!onAdd && (
              <label className="muted flex shrink-0 items-center justify-between gap-3">
                {t('gui.channels.timer_label')}
                <span className="flex items-center gap-2">
                  <Input
                    type="number"
                    min={1}
                    max={1440}
                    step={1}
                    className="w-25!"
                    aria-label={t('gui.channels.manual_timer')}
                    placeholder={t('gui.channels.timer_none')}
                    value={minutes}
                    disabled={disabled}
                    onChange={(event) => setMinutes(event.target.value)}
                  />
                  {t('gui.channels.timer_unit')}
                </span>
              </label>
            )}
            {error && <Notice error>{error}</Notice>}
          </form>
        )}
      </div>
    </>
  );
}
