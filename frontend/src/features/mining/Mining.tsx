import { Link } from '../../app/accountNavigation';
import Watchtime from './Watchtime';
import CurrentWatch from './CurrentWatch';
import MiningPreferences from './MiningPreferences';
import UpNext, { type useUpNextState } from './UpNext';
import ChannelPicker from './ChannelPicker';
import ChannelLink from './ChannelLink';
import { Icon } from '@mdi/react';
import { useEffect, useRef, useState, type RefObject } from 'react';
import { useSearchParams } from 'react-router';
import { mdiPencil, mdiPlayCircleOutline, mdiChevronLeft, mdiChevronRight } from '@mdi/js';
import { InventoryRefreshButton } from '../../shared/ui/InventoryRefreshButton';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import { Art, IconButton, Empty, Search, Notice, useAction } from '../../shared/ui/index';
export default function Mining({ upNext }: { upNext: ReturnType<typeof useUpNextState> }) {
  const { data, connected, autosave } = useMiner();
  const t = useT();
  const [params] = useSearchParams();
  const action = useAction();
  const edit = params.get('edit') === 'priorities';
  const editLink = useRef<HTMLAnchorElement>(null);
  const previousEdit = useRef(edit);
  useEffect(() => {
    if (previousEdit.current && !edit) editLink.current?.focus({ preventScroll: true });
    previousEdit.current = edit;
  }, [edit]);
  if (!data) return <Empty title={t('loading')} />;
  if (edit) return <MiningPreferences />;
  // Wait for the settings acknowledgement before replacing the active mode.
  const mode = data.settings.mining_mode ?? 'drops';
  const switching = !!autosave.draft && autosave.draft.mining_mode !== data.settings.mining_mode;
  return (
    <div className="mining-workspace flex flex-col gap-5 xl:min-h-0 xl:flex-1">
      <header className="flex shrink-0 flex-wrap items-center gap-x-2 gap-y-1 sm:gap-x-4">
        <h1 className="text-[22px] font-semibold">{t('mining')}</h1>
        <div
          role="group"
          aria-label={t('mining_mode')}
          className="me-auto flex rounded-md border border-divider bg-surface p-0.5"
        >
          {(['drops', 'watchtime'] as const).map((value) => (
            <button
              key={value}
              type="button"
              aria-pressed={mode === value}
              disabled={!connected || (switching && !autosave.error)}
              className="relative min-h-7 rounded border border-transparent px-2 text-[13px] font-medium text-muted transition-colors before:absolute before:inset-x-0 before:-inset-y-[9px] hover:text-soft aria-pressed:bg-hover aria-pressed:text-text sm:px-3 md:min-h-[30px] md:before:hidden"
              onClick={() => {
                if (value !== mode || switching) autosave.change('mining_mode', value);
              }}
            >
              {t(`mode_${value}`)}
            </button>
          ))}
        </div>
        <InventoryRefreshButton />
      </header>
      <CurrentWatch action={action} />
      {mode === 'watchtime' ? (
        <Watchtime />
      ) : (
        <Drops upNext={upNext} editLink={editLink} action={action} />
      )}
    </div>
  );
}

function Drops({
  upNext,
  editLink,
  action,
}: {
  upNext: ReturnType<typeof useUpNextState>;
  editLink: RefObject<HTMLAnchorElement | null>;
  action: ReturnType<typeof useAction>;
}) {
  const { data, connected, request } = useMiner();
  const t = useT();
  const [params, setParams] = useSearchParams();
  const search = params.get('q') ?? '';
  const channelList = useRef<HTMLDivElement>(null);
  function setSearch(value: string) {
    const next = new URLSearchParams(params);
    value ? next.set('q', value) : next.delete('q');
    next.delete('channels_page');
    channelList.current?.scrollTo({ top: 0 });
    setParams(next, { replace: true });
  }
  function setChannelPage(page: number) {
    const next = new URLSearchParams(params);
    page ? next.set('channels_page', String(page)) : next.delete('channels_page');
    channelList.current?.scrollTo({ top: 0 });
    setParams(next, { replace: true });
  }
  const [enterChannel, setEnterChannel] = useState(false);
  if (!data) return null;
  const channels = data.channels
    .filter(
      (channel) =>
        !channel.watchtime_only &&
        `${channel.name} ${channel.game ?? ''}`
          .toLocaleLowerCase()
          .includes(search.toLocaleLowerCase()),
    )
    .sort(
      (a, b) => Number(b.watching) - Number(a.watching) || (b.viewers ?? -1) - (a.viewers ?? -1),
    );
  const channelPages = Math.max(1, Math.ceil(channels.length / 25));
  const requestedPage = Number(params.get('channels_page') ?? 0);
  const channelPage = Number.isSafeInteger(requestedPage)
    ? Math.max(0, Math.min(requestedPage, channelPages - 1))
    : 0;
  return (
    <div className="grid gap-5 xl:min-h-[260px] xl:grid-cols-2 xl:flex-1 xl:[contain:size]">
      <section className="panel order-2 flex min-h-0 flex-col overflow-hidden xl:order-1">
        <div className="shrink-0 space-y-4 border-b border-divider p-4">
          <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
            <h2 id="channels-heading" className="section-title">
              {t('gui.channels.name')}
            </h2>
            <div className="flex items-center gap-3">
              <span className="muted tabular-nums">{channels.length}</span>
              {channelPages > 1 && (
                <nav className="flex items-center gap-1" aria-label={t('channel_pages')}>
                  <IconButton
                    path={mdiChevronLeft}
                    label={t('gui.history.previous')}
                    disabled={channelPage === 0}
                    onClick={() => setChannelPage(channelPage - 1)}
                  />
                  <span className="muted whitespace-nowrap tabular-nums">
                    {channelPage + 1} / {channelPages}
                  </span>
                  <IconButton
                    path={mdiChevronRight}
                    label={t('gui.history.next')}
                    disabled={channelPage + 1 >= channelPages}
                    onClick={() => setChannelPage(channelPage + 1)}
                  />
                </nav>
              )}
              <ChannelPicker open={enterChannel} onOpenChange={setEnterChannel} action={action} />
            </div>
          </div>
          <Search value={search} onChange={setSearch} label={t('search_channels')} />
        </div>
        <div
          id="channels-list"
          ref={channelList}
          data-restore-scroll
          className="scroll-list min-h-0 max-h-[440px] overflow-y-auto focus-visible:bg-field xl:max-h-none xl:flex-1"
          role="region"
          aria-labelledby="channels-heading"
          tabIndex={0}
        >
          {(action.error || data.manual_mode.error) && (
            <div className={`p-4 ${enterChannel ? 'invisible' : ''}`} aria-hidden={enterChannel}>
              <Notice error>{action.error || data.manual_mode.error}</Notice>
            </div>
          )}
          {channels.slice(channelPage * 25, (channelPage + 1) * 25).map((channel) => (
            <div className="row flex-wrap sm:flex-nowrap" key={channel.id}>
              <Art url={channel.avatar_url ?? channel.game_icon} avatar={!!channel.avatar_url} />
              <div className="min-w-0 flex-1">
                <ChannelLink channel={channel} />
                <p className="muted truncate">
                  {channel.online ? (
                    <>
                      {channel.game ?? t('unknown_game')},{' '}
                      {channel.viewers?.toLocaleString() ?? '—'} {t('gui.channels.viewers')}
                    </>
                  ) : (
                    t('gui.channels.offline')
                  )}
                </p>
              </div>
              {channel.watching ? (
                <span className="muted">{t('watching_now')}</span>
              ) : (
                <IconButton
                  path={mdiPlayCircleOutline}
                  label={t('watch_channel', { channel: channel.name })}
                  disabled={!connected || !data.login.user_id || action.busy}
                  onClick={() =>
                    void action.run(() =>
                      request('/api/channels/select', { channel_id: channel.id }),
                    )
                  }
                />
              )}
            </div>
          ))}
          {!channels.length && (
            <Empty title={t(search ? 'no_matches' : 'gui.channels.no_channels')} />
          )}
        </div>
      </section>
      <section className="panel order-1 flex min-h-0 flex-col overflow-hidden xl:order-2">
        <div className="flex shrink-0 items-center justify-between border-b border-divider p-4">
          <h2 id="up-next-heading" className="section-title">
            {t('up_next')}
          </h2>
          <Link
            ref={editLink}
            className="icon-button"
            aria-label={t('edit')}
            title={t('edit')}
            to="/?edit=priorities"
          >
            <Icon className="mdi-icon" path={mdiPencil} />
          </Link>
        </div>
        <div
          id="up-next-list"
          data-restore-scroll
          className="scroll-list min-h-0 max-h-[440px] scroll-pt-20 overflow-y-auto focus-visible:bg-field xl:max-h-none xl:flex-1"
          role="region"
          aria-labelledby="up-next-heading"
          tabIndex={0}
        >
          <UpNext
            games={data.wanted_items}
            target={data.settings.reward_target}
            disclosure={upNext}
          />
        </div>
      </section>
    </div>
  );
}
