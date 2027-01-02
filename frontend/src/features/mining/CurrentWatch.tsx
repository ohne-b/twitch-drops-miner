import { Icon } from '@mdi/react';
import { mdiRefreshAuto, mdiPause, mdiPlay } from '@mdi/js';
import { Link } from '../../app/accountNavigation';
import { useMiner } from '../../app/MinerProvider';
import { useT } from '../../shared/lib/i18n';
import { ProgressReadout } from '../../shared/ui/ProgressReadout';
import {
  Art,
  IconButton,
  Empty,
  ProgressBar,
  type useAction,
  dateTime,
  ConfirmedTime,
} from '../../shared/ui/index';
import { CampaignLink } from '../campaigns/CampaignLink';
import ChannelLink from './ChannelLink';

export default function CurrentWatch({
  action,
  preferences,
}: {
  action: ReturnType<typeof useAction>;
  preferences: string;
}) {
  const { data, connected, request, autosave } = useMiner();
  const t = useT();
  if (!data) return null;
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
  const watchtime =
    data.settings.mining_mode === 'watchtime' || (data.mining?.watchtime && !paused);
  const progress = watchtime ? null : data.current_drop;
  const campaign = data.campaigns.find((item) => item.id === progress?.campaign_id);
  const reward = campaign?.drops.find((drop) => drop.id === progress?.drop_id);
  const watching = data.channels.find((channel) => channel.watching);
  const watchingLabel = watching && (
    <span>
      {t('watching_now')} <ChannelLink channel={watching} className="" />
    </span>
  );
  return (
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
      {watchtime ? (
        <WatchtimeStatus paused={paused} />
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
          <Link className="button" to={data.login.user_id ? preferences : '/settings#account'}>
            {data.login.user_id ? t('choose_games') : t('account')}
          </Link>
        </Empty>
      )}
    </section>
  );
}

function WatchtimeStatus({ paused }: { paused: boolean }) {
  const { data, connected } = useMiner();
  const t = useT();
  if (!data) return null;
  const saved = data.settings.streamers_to_watch;
  const watching =
    data.mining?.state === 'watching' && data.mining.watchtime
      ? data.channels.find(
          (channel) =>
            channel.watching && channel.online && saved.some((item) => item.id === channel.id),
        )
      : undefined;
  if (!connected || !data.login.user_id || paused || !watching) {
    return (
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
  return (
    <div className="flex items-center gap-4">
      <Art url={watching.avatar_url} className="size-14" avatar />
      <div className="min-w-0">
        <ChannelLink channel={watching} className="text-lg font-semibold" />
        {watching.game && <p className="muted mt-1">{watching.game}</p>}
      </div>
    </div>
  );
}
