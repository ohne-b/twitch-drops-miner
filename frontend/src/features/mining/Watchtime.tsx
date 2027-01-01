import { useRef, useState, type ReactNode } from 'react';
import { Link } from '../../app/accountNavigation';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import type { Streamer } from '../../shared/lib/types';
import { Art, Empty, HelpButton } from '../../shared/ui';
import ChannelPicker from './ChannelPicker';
import ChannelLink from './ChannelLink';
import { PriorityList } from './PriorityList';

const maxStreamers = 199;

export default function Watchtime({
  paused,
  pauseButton,
}: {
  paused: boolean;
  pauseButton: ReactNode;
}) {
  const t = useT();
  return (
    <>
      <section className="panel shrink-0 p-4 md:px-5 md:py-6" aria-labelledby="mining-heading">
        <div className="mb-4 flex items-center justify-between gap-3 md:mb-5">
          <h2 id="mining-heading" className="section-title">
            {t(paused ? 'paused' : 'now_watching')}
          </h2>
          {pauseButton}
        </div>
        <WatchtimeDetails paused={paused} />
      </section>
      <ChannelPanel />
    </>
  );
}

export function WatchtimeDetails({ paused }: { paused: boolean }) {
  const { data, connected } = useMiner();
  const t = useT();
  if (!data) return null;
  const saved = data.settings.streamers_to_watch;
  const watching =
    connected && data.login.user_id && !paused && data.mining?.state === 'watching'
      ? data.channels.find(
          (channel) =>
            channel.watching && channel.online && saved.some((item) => item.id === channel.id),
        )
      : undefined;

  return watching ? (
    <div className="flex items-center gap-4">
      <Art url={watching.avatar_url} className="size-14" avatar />
      <div className="min-w-0">
        <ChannelLink channel={watching} className="text-lg font-semibold" />
        {watching.game && <p className="muted mt-1">{watching.game}</p>}
      </div>
    </div>
  ) : (
    <Empty
      className="py-5"
      title={t(
        !connected
          ? 'tab_disconnected'
          : !data.login.user_id
            ? 'mining_state_account_required'
            : paused
              ? 'watchtime_paused'
              : !saved.length
                ? 'watchtime_start'
                : data.mining?.state === 'waiting_channel'
                  ? 'watchtime_waiting'
                  : 'checking_streamers',
      )}
    >
      {!data.login.user_id && (
        <Link className="button" to="/settings#account">
          {t('account')}
        </Link>
      )}
    </Empty>
  );
}

export function ChannelPanel({
  count,
  controls,
  search,
  children,
}: {
  count?: number;
  controls?: ReactNode;
  search?: ReactNode;
  children?: ReactNode;
}) {
  const { data, connected, autosave } = useMiner();
  const t = useT();
  const [view, setView] = useState<'channels' | 'streamers'>('channels');
  const [open, setOpen] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  if (!data) return null;
  const mode = data.settings.mining_mode ?? 'hybrid';
  const priorities = mode === 'watchtime' || (mode === 'hybrid' && view === 'streamers');
  const streamers = autosave.draft?.streamers_to_watch ?? data.settings.streamers_to_watch;
  const channels = new Map(priorities ? data.channels.map((channel) => [channel.id, channel]) : []);

  function add(streamer: Streamer) {
    if (streamers.some((item) => item.id === streamer.id || item.login === streamer.login))
      return t('already_added');
    if (streamers.length >= maxStreamers) return t('streamer_limit', { count: maxStreamers });
    autosave.change('streamers_to_watch', [...streamers, streamer]);
    return undefined;
  }

  return (
    <section
      className={`panel flex min-h-0 flex-col overflow-hidden ${mode === 'watchtime' ? 'xl:min-h-[220px] xl:flex-1 xl:[contain:size]' : 'order-2 xl:order-1'}`}
    >
      <div className="shrink-0 space-y-4 border-b border-divider p-4">
        <div className="flex flex-wrap items-center justify-between gap-x-2 gap-y-1">
          {mode === 'hybrid' ? (
            <div className="flex items-center gap-1">
              <div
                role="group"
                aria-label={t('channel_lists')}
                className="flex rounded-md border border-divider p-0.5"
              >
                {(['channels', 'streamers'] as const).map((value) => (
                  <button
                    key={value}
                    type="button"
                    id={`${value}-heading`}
                    className="mining-option max-[380px]:px-1"
                    aria-pressed={view === value}
                    onClick={() => setView(value)}
                  >
                    {t(value === 'channels' ? 'gui.channels.name' : 'streamers')}
                  </button>
                ))}
              </div>
              <HelpButton label={t('mode_hybrid')} text={t('hybrid_help')} />
            </div>
          ) : priorities ? (
            <div className="flex items-center gap-1">
              <h2 id="streamers-heading" className="section-title">
                {t('streamers')}
              </h2>
              <HelpButton label={t('streamer_priorities')} text={t('streamer_help')} />
            </div>
          ) : (
            <h2 id="channels-heading" className="section-title">
              {t('gui.channels.name')}
            </h2>
          )}
          <div className="ms-auto flex items-center gap-3">
            <span
              className={`muted tabular-nums ${mode === 'hybrid' ? 'max-[380px]:sr-only' : ''}`}
            >
              {priorities ? streamers.length : count}
            </span>
            {priorities ? (
              <ChannelPicker open={open} onOpenChange={setOpen} onAdd={add} />
            ) : (
              controls
            )}
          </div>
        </div>
        {!priorities && search}
      </div>
      {priorities ? (
        <div
          id="streamers-list"
          ref={list}
          role="region"
          aria-labelledby="streamers-heading"
          tabIndex={0}
          data-restore-scroll
          className="scroll-list min-h-0 max-h-[440px] scroll-py-1 overflow-y-auto focus-visible:bg-field xl:max-h-none xl:flex-1"
        >
          <fieldset className="min-w-0" disabled={!connected}>
            <PriorityList
              items={streamers}
              label={t('streamer_priorities')}
              empty={t('no_streamers')}
              onChange={(items) => autosave.change('streamers_to_watch', items)}
              scrollContainer={list}
            >
              {(item) => {
                const channel = connected && data.login.user_id ? channels.get(item.id) : undefined;
                const current =
                  channel?.watching &&
                  channel.online &&
                  !data.settings.mining_paused &&
                  data.mining?.state === 'watching';
                return (
                  <>
                    <Art url={channel?.avatar_url} avatar />
                    <div className="min-w-0 flex-1 sm:flex sm:items-center sm:gap-3">
                      <div className="min-w-0 flex-1">
                        <ChannelLink channel={channel?.login ? channel : item} />
                        {channel?.online && channel.game && (
                          <p className="muted hidden truncate sm:block">{channel.game}</p>
                        )}
                      </div>
                      <span className={current ? 'text-[13px] font-medium text-accent' : 'muted'}>
                        {t(
                          current
                            ? 'watching_now'
                            : !channel
                              ? 'streamer_unknown'
                              : channel.online
                                ? 'gui.channels.live'
                                : 'gui.channels.offline',
                        )}
                      </span>
                    </div>
                  </>
                );
              }}
            </PriorityList>
          </fieldset>
        </div>
      ) : (
        children
      )}
    </section>
  );
}
