import { useRef, useState, type ReactNode } from 'react';
import { Link } from '../../app/accountNavigation';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import type { Streamer } from '../../shared/lib/types';
import { Art, Empty, HelpButton } from '../../shared/ui';
import ChannelPicker from './ChannelPicker';
import { PriorityList } from './PriorityList';

const maxStreamers = 199;

export default function Watchtime({
  paused,
  pauseButton,
}: {
  paused: boolean;
  pauseButton: ReactNode;
}) {
  const { data, connected, autosave } = useMiner();
  const t = useT();
  const [open, setOpen] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  if (!data) return null;
  const saved = data.settings.streamers_to_watch;
  const streamers = autosave.draft?.streamers_to_watch ?? saved;
  const channels = new Map(data.channels.map((channel) => [channel.id, channel]));
  const watching =
    connected && data.login.user_id && !paused && data.mining?.state === 'watching'
      ? data.channels.find(
          (channel) =>
            channel.watching && channel.online && saved.some((item) => item.id === channel.id),
        )
      : undefined;

  function add(streamer: Streamer) {
    if (streamers.some((item) => item.id === streamer.id || item.login === streamer.login))
      return t('already_added');
    if (streamers.length >= maxStreamers) return t('streamer_limit', { count: maxStreamers });
    autosave.change('streamers_to_watch', [...streamers, streamer]);
    return undefined;
  }

  return (
    <>
      <section className="panel shrink-0 p-4 md:px-5 md:py-6" aria-labelledby="mining-heading">
        <div className="mb-4 flex items-center justify-between gap-3 md:mb-5">
          <h2 id="mining-heading" className="section-title">
            {t(paused ? 'paused' : 'now_watching')}
          </h2>
          {pauseButton}
        </div>
        {watching ? (
          <div className="flex items-center gap-4">
            <Art url={watching.avatar_url} className="size-14 rounded-full" />
            <div className="min-w-0">
              <a
                className="text-lg font-semibold hover:underline"
                href={`https://www.twitch.tv/${encodeURIComponent(watching.login || watching.name)}`}
                target="_blank"
                rel="noreferrer"
              >
                {watching.name}
              </a>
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
        )}
      </section>
      <section className="panel flex min-h-0 flex-col overflow-hidden xl:min-h-[220px] xl:flex-1 xl:[contain:size]">
        <div className="flex shrink-0 items-center justify-between gap-2 border-b border-divider p-4">
          <div className="flex items-center gap-1">
            <h2 id="streamers-heading" className="section-title">
              {t('streamers')}
            </h2>
            <HelpButton label={t('streamer_priorities')} text={t('streamer_help')} />
          </div>
          <div className="flex items-center gap-3">
            <span className="muted tabular-nums">{streamers.length}</span>
            <ChannelPicker open={open} onOpenChange={setOpen} onAdd={add} />
          </div>
        </div>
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
                const current = item.id === watching?.id;
                return (
                  <>
                    <Art url={channel?.avatar_url} className="size-9 rounded-full" />
                    <div className="min-w-0 flex-1 sm:flex sm:items-center sm:gap-3">
                      <div className="min-w-0 flex-1">
                        <a
                          className="font-medium hover:underline"
                          href={`https://www.twitch.tv/${encodeURIComponent(channel?.login || item.login)}`}
                          target="_blank"
                          rel="noreferrer"
                        >
                          {channel?.name || item.name}
                        </a>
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
      </section>
    </>
  );
}
