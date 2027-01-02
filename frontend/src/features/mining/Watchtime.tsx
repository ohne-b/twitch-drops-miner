import { useRef, useState, type ReactNode } from 'react';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import type { Streamer } from '../../shared/lib/types';
import { Art, HelpButton } from '../../shared/ui';
import ChannelPicker from './ChannelPicker';
import ChannelLink from './ChannelLink';
import { PriorityList } from './PriorityList';

const maxStreamers = 199;

export default function Watchtime({ editButton }: { editButton: ReactNode }) {
  const { data, connected, autosave } = useMiner();
  const t = useT();
  const [open, setOpen] = useState(false);
  const list = useRef<HTMLDivElement>(null);
  if (!data) return null;
  const streamers = autosave.draft?.streamers_to_watch ?? data.settings.streamers_to_watch;
  const channels = new Map(data.channels.map((channel) => [channel.id, channel]));
  function add(streamer: Streamer) {
    if (streamers.some((item) => item.id === streamer.id || item.login === streamer.login))
      return t('already_added');
    if (streamers.length >= maxStreamers) return t('streamer_limit', { count: maxStreamers });
    autosave.change('streamers_to_watch', [...streamers, streamer]);
    return undefined;
  }

  return (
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
          {editButton}
          <ChannelPicker open={open} onOpenChange={setOpen} onAdd={add} />
        </div>
      </div>
      {data.settings.mining_mode === 'drops' && !data.settings.watchtime_fallback && (
        <p className="muted px-4 pt-4">{t('watchtime_fallback_off')}</p>
      )}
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
              const current = channel?.watching && channel.online && !data.settings.mining_paused;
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
    </section>
  );
}
