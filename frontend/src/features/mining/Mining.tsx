import { Link } from '../../app/accountNavigation';
import Watchtime, { WatchingStreamer } from './Watchtime';
import MiningPreferences from './MiningPreferences';
import UpNext, { type useUpNextState } from './UpNext';
import ChannelPicker from './ChannelPicker';
import ChannelLink from './ChannelLink';
import { CampaignLink } from '../campaigns/CampaignLink';
import { Icon } from '@mdi/react';
import { useEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { useSearchParams } from 'react-router';
import {
  mdiPencil,
  mdiRefreshAuto,
  mdiPlayCircleOutline,
  mdiPause,
  mdiPlay,
  mdiChevronLeft,
  mdiChevronRight,
} from '@mdi/js';
import { InventoryRefreshButton } from '../../shared/ui/InventoryRefreshButton';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import { ProgressReadout } from '../../shared/ui/ProgressReadout';
import {
  Art,
  IconButton,
  Empty,
  ProgressBar,
  Search,
  Notice,
  useAction,
  dateTime,
  ConfirmedTime,
} from '../../shared/ui/index';
export default function Mining({ upNext }: { upNext: ReturnType<typeof useUpNextState> }) {
  const { data, connected, autosave } = useMiner();
  const t = useT();
  const [params] = useSearchParams();
  const edit = params.get('edit') === 'priorities';
  const editLink = useRef<HTMLAnchorElement>(null);
  const previousEdit = useRef(edit);
  useEffect(() => {
    if (previousEdit.current && !edit) editLink.current?.focus({ preventScroll: true });
    previousEdit.current = edit;
  }, [edit]);
  if (!data) return <Empty title={t('loading')} />;
  if (edit) return <MiningPreferences />;
  const resuming = !data.settings.mining_paused && data.mining?.state === 'paused';
  const paused = data.settings.mining_paused || resuming;
  const pauseBusy = autosave.pending || autosave.busy || resuming;
  const pauseButton = (
    <IconButton
      path={paused ? mdiPlay : mdiPause}
      label={t(paused ? 'resume_mining' : 'pause_mining')}
      disabled={!connected || !data.login.user_id || pauseBusy}
      aria-busy={pauseBusy}
      onClick={() => autosave.change('mining_paused', !paused)}
    />
  );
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
      {mode === 'watchtime' ? (
        <Watchtime paused={paused} pauseButton={pauseButton} />
      ) : (
        <Drops upNext={upNext} editLink={editLink} paused={paused} pauseButton={pauseButton} />
      )}
    </div>
  );
}

function Drops({
  upNext,
  editLink,
  paused,
  pauseButton,
}: {
  upNext: ReturnType<typeof useUpNextState>;
  editLink: RefObject<HTMLAnchorElement | null>;
  paused: boolean;
  pauseButton: ReactNode;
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
  const action = useAction();
  if (!data) return null;
  const watchtime = data.mining?.watchtime && !paused;
  const progress = watchtime ? null : data.current_drop;
  const campaign = data.campaigns.find((item) => item.id === progress?.campaign_id);
  const reward = campaign?.drops.find((drop) => drop.id === progress?.drop_id);
  const watching = data.channels.find((channel) => channel.watching);
  const watchingLabel = watching && (
    <span>
      {t('watching_now')} <ChannelLink channel={watching} className="" />
    </span>
  );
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
    <>
      <section className="panel shrink-0 p-4 md:px-5 md:py-6" aria-labelledby="mining-heading">
        <div className="mb-4 flex flex-wrap items-center justify-between gap-x-3 gap-y-2 md:mb-5">
          <h2 id="mining-heading" className="section-title">
            {t(paused ? 'paused' : watchtime ? 'now_watching' : 'now_mining')}
          </h2>
          <div className="ms-auto flex flex-wrap items-center justify-end gap-x-3 gap-y-2">
            {progress?.confirmed_at && (
              <ConfirmedTime
                value={progress.confirmed_at}
                className="text-right text-xs text-[#888888]"
              />
            )}
            {data.manual_mode.active || data.manual_mode.pending_channel ? (
              <div className="flex items-center gap-2">
                <div className="text-right">
                  <span className="muted">{t('manual')}</span>
                  {data.manual_mode.expires_at && (
                    <p className="text-xs text-muted">
                      {t('gui.channels.auto_at', {
                        time: dateTime(data.manual_mode.expires_at, true),
                      })}
                    </p>
                  )}
                </div>
                <IconButton
                  path={mdiRefreshAuto}
                  label={t('gui.progress.return_to_auto')}
                  disabled={!connected || action.busy}
                  onClick={() => void action.run(() => request('/api/mode/exit-manual', {}))}
                />
              </div>
            ) : watchtime ? (
              <span className="muted">{t('mode_watchtime')}</span>
            ) : (
              <span
                role="img"
                aria-label={t('automatic')}
                title={t('automatic')}
                className="text-muted"
              >
                <Icon className="mdi-icon" path={mdiRefreshAuto} />
              </span>
            )}
            {pauseButton}
          </div>
        </div>
        {watchtime && (!connected || !data.login.user_id) ? (
          <Empty
            className="py-5"
            title={t(connected ? 'mining_state_account_required' : 'tab_disconnected')}
          />
        ) : watchtime && watching ? (
          <WatchingStreamer channel={watching} />
        ) : progress ? (
          <>
            <div className="flex items-center gap-3 md:gap-4">
              <Art
                url={reward?.benefits[0]?.image_url || campaign?.game_box_art_url}
                className="size-22"
                fit={reward?.benefits[0]?.image_url ? 'contain' : 'cover'}
              />
              <div className="min-w-0 flex-1">
                <CampaignLink
                  id="mining-drop-details"
                  className="text-lg font-semibold hover:underline"
                  to={`/campaigns?campaign=${encodeURIComponent(progress.campaign_id)}&drop=${encodeURIComponent(progress.drop_id)}`}
                >
                  {progress.drop_name}
                </CampaignLink>
                <p className="muted mt-1">
                  {progress.game_name} / {progress.campaign_name}
                </p>
                {watching && !paused && <p className="muted mt-2">{watchingLabel}</p>}
              </div>
            </div>
            <div className="mt-4 md:mt-5">
              {!paused &&
                data.mining?.state !== 'watching' &&
                data.mining?.state !== 'awaiting_progress' && (
                  <p className="muted mb-3">
                    {t(
                      data.mining && data.mining.state !== 'unknown'
                        ? `mining_state_${data.mining.state}`
                        : `eligibility_${reward?.eligibility ?? 'unknown'}`,
                    )}
                  </p>
                )}
              <ProgressBar
                current={progress.confirmed_at ? (progress.confirmed_minutes ?? 0) : 0}
                total={progress.required_minutes}
                label={progress.drop_name}
                description={progress.confirmed_at ? undefined : t('progress_unknown')}
              />
              <ProgressReadout
                progress={progress}
                campaignId={progress.campaign_id}
                dropId={progress.drop_id}
                className="mt-2"
              />
            </div>
          </>
        ) : paused ? (
          <Empty className="py-5" title={t('paused_help')} />
        ) : data.manual_mode.active ? (
          <p className="font-medium">
            {watching
              ? watchingLabel
              : t('gui.channels.waiting_for_live', {
                  channel: data.manual_mode.channel_name ?? '',
                })}
          </p>
        ) : (
          <Empty
            className="py-5"
            title={t(
              data.mining?.state === 'watching'
                ? 'progress_unknown'
                : data.mining && data.mining.state !== 'unknown'
                  ? `mining_state_${data.mining.state}`
                  : 'gui.progress.no_drop',
            )}
            detail={t(
              !data.login.user_id
                ? 'connect_help'
                : data.settings.games_to_watch.length ||
                    data.settings.auto_mine_badges ||
                    data.settings.auto_mine_emotes ||
                    (data.settings.reward_target && data.mining?.state !== 'no_selection')
                  ? 'waiting_help'
                  : 'select_games_help',
            )}
          >
            <Link
              className="button"
              to={data.login.user_id ? '/?edit=priorities' : '/settings#account'}
            >
              {data.login.user_id ? t('choose_games') : t('account')}
            </Link>
          </Empty>
        )}
      </section>
      {/* Long lists must not contribute to the page's intrinsic minimum height. */}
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
    </>
  );
}
