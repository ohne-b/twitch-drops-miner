use std::collections::BTreeSet;

use chrono::DateTime;

use super::*;
use crate::dto::{MiningState, MiningStatus, Progress};
use crate::twitch::channels::MAX_CHANNELS;

impl Mining {
    pub(super) fn active_drop(
        &self,
        settings: &Settings,
        now: chrono::DateTime<Utc>,
    ) -> Option<(&Campaign, &Drop)> {
        if settings.watchtime() || self.watch_source == Source::Streamers {
            return None;
        }
        self.channels
            .iter()
            .find(|c| Some(c.identity.id) == self.watching)
            .and_then(|channel| {
                let reported = self
                    .last_progress
                    .as_ref()
                    .and_then(|(id, _)| self.reported_drop(id, channel.identity.id, settings));
                if self.manual.is_some() {
                    return reported;
                }
                reported.or_else(|| {
                    self.campaigns
                        .iter()
                        .filter(|c| c.can_watch(channel, settings, now))
                        .filter_map(|c| c.first_drop(settings, now).map(|d| (c, d)))
                        .min_by_key(|(c, d)| {
                            (c.mining_priority(settings, now), d.remaining_minutes())
                        })
                })
            })
    }

    fn has_mining_selection(&self, settings: &Settings, now: DateTime<Utc>) -> bool {
        settings.has_mining_selection()
            || self
                .campaigns
                .iter()
                .any(|c| c.has_pending_target(settings, now))
    }

    pub(super) async fn idle_status(&self, settings: &Settings) {
        if settings.mining_paused {
            self.app.status(message("status.paused", &[])).await;
            return;
        }
        let now = Utc::now();
        let key = if !self.streamers.is_empty() && self.manual.is_none() {
            "status.watchtime_waiting"
        } else if !self.has_mining_selection(settings, now) {
            "status.no_selection"
        } else if !self
            .campaigns
            .iter()
            .any(|c| c.can_earn_within(settings, now, now + chrono::Duration::hours(1)))
        {
            "status.no_campaign"
        } else {
            "status.no_channel"
        };
        let text = message(key, &[]);
        self.app.status(text).await;
        self.app.activity(key, &[]).await;
    }

    pub(super) async fn publish(&self, settings: &Settings) -> Result<(), TwitchError> {
        self.publish_snapshot(settings, None).await
    }

    pub(super) async fn publish_snapshot(
        &self,
        settings: &Settings,
        refresh_sequence: Option<u64>,
    ) -> Result<(), TwitchError> {
        let now = Utc::now();
        let live: Vec<_> = self
            .campaigns
            .iter()
            .filter(|c| c.drops.iter().any(|d| d.watch_reward()))
            .map(|c| c.view(settings, now))
            .collect();
        let app = self.app.clone();
        let campaigns = tokio::task::spawn_blocking(move || {
            let mut archive = app.archive.blocking_lock();
            archive.update(&live)?;
            Ok::<_, anyhow::Error>(archive.merge(live, now))
        })
        .await
        .map_err(|_| TwitchError::Storage)?
        .map_err(|_| TwitchError::Storage)?;
        let mineable: Vec<_> = self
            .campaigns
            .iter()
            .filter(|c| !settings.watchtime() && c.can_mine(settings, now))
            .collect();
        let watching = self.watching.filter(|_| !settings.mining_paused);
        let mut seen = HashSet::new();
        let mut channels: Vec<_> = self
            .channels
            .iter()
            .filter(|channel| {
                self.manual
                    .is_some_and(|manual| manual.channel == channel.identity.id)
                    || mineable.iter().any(|c| c.matches_channel(channel))
            })
            .map(|c| c.view(watching, &self.campaigns))
            .chain(
                self.streamers
                    .iter()
                    // An unresolved lookup is distinct from an explicit offline answer.
                    .filter(|c| c.online() || !self.refresh_streamers.contains_key(&c.identity.id))
                    .map(|c| {
                        let mut view = c.view(watching, &self.campaigns);
                        view.watchtime_only = true;
                        view
                    }),
            )
            .filter(|c| seen.insert(c.id))
            .collect();
        if channels.len() > MAX_CHANNELS {
            channels.sort_by_key(|c| !c.watching);
            channels.truncate(MAX_CHANNELS);
        }
        let (wanted, active, progress) = if settings.watchtime() {
            (vec![], None, None)
        } else {
            let paused_progress = if settings.mining_paused {
                self.app.snapshot.read().await.current_drop.clone()
            } else {
                None
            };
            let (active, progress) = self.project_progress(settings, now, paused_progress);
            (
                wanted_items(&self.campaigns, settings, now),
                active,
                progress,
            )
        };
        let mining = MiningStatus {
            state: self.mining_state(
                settings,
                now,
                active.map(|(_, drop)| drop),
                !wanted.is_empty(),
            ),
            channel_id: watching,
            watchtime: watching.is_some() && self.watch_source == Source::Streamers,
            campaign_id: active.map(|(campaign, _)| campaign.id.clone()),
            drop_id: active.map(|(_, drop)| drop.id.clone()),
            priority: active
                .map(|(campaign, _)| campaign.priority_context(settings, now))
                .unwrap_or_default(),
        };
        let manual = self.manual_mode(now);
        let games: Vec<_> = self
            .campaigns
            .iter()
            .map(|c| &c.game.name)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect();
        {
            let mut state = self.app.snapshot.write().await;
            state.campaigns = campaigns;
            // Inventory can read new settings before reselection, or finish
            // archiving after a save. Only publish a matching watch.
            let saved = &state.settings.values;
            if self.mode == settings.mining_mode
                && self.seen.mode_revision == saved.mode_revision
                && settings.mode_revision == saved.mode_revision
                && self.pause_revision == saved.pause_revision
                && settings.pause_revision == saved.pause_revision
                && saved.mining_mode == settings.mining_mode
                && saved.saved_streamers() == settings.saved_streamers()
                && self.matches_streamers(saved)
            {
                if settings.watchtime()
                    || mining.watchtime
                    || (!self.streamers.is_empty()
                        && self.watching.is_none()
                        && self.manual.is_none())
                {
                    state.status = match mining.state {
                        MiningState::NoSelection => message("status.watchtime_empty", &[]),
                        MiningState::WaitingChannel => message("status.watchtime_waiting", &[]),
                        MiningState::Discovering => message("gui.status.gathering", &[]),
                        MiningState::Paused => message("status.paused", &[]),
                        _ => channels
                            .iter()
                            .find(|c| c.watching)
                            .map(|c| message("status.watching", &[("channel", &c.name)]))
                            .unwrap_or_default(),
                    };
                }
                state.channels = channels;
                state.current_drop = progress;
                state.wanted_items = wanted;
                state.manual_mode = manual;
                state.mining = mining;
            }
            state.inventory_status = self.status.clone();
            state.settings.games_available = games;
            state.settings.refresh_game_keys();
            if let Some(sequence) = refresh_sequence {
                state.inventory_refresh.finish(sequence, None);
            }
        }
        Ok(())
    }

    fn project_progress(
        &self,
        settings: &Settings,
        now: DateTime<Utc>,
        paused_progress: Option<Progress>,
    ) -> (Option<(&Campaign, &Drop)>, Option<Progress>) {
        let retained = paused_progress.as_ref().and_then(|progress| {
            self.campaigns
                .iter()
                .find(|c| c.id == progress.campaign_id)
                .and_then(|c| {
                    c.drops
                        .iter()
                        .find(|d| d.id == progress.drop_id)
                        .map(|d| (c, d))
                })
        });
        let active = if paused_progress.is_some() {
            retained
        } else {
            self.active_drop(settings, now)
        };
        let progress = active
            .map(|(campaign, drop)| {
                let mut progress = campaign.progress(drop);
                progress.countdown_running = self.manual.is_none()
                    && !drop.progress_disputed
                    && drop.confirmed_at.is_some()
                    && self.watch_channel(settings).is_some_and(|channel| {
                        campaign.can_watch(channel, settings, now)
                            && self.progress_eligible(&drop.id, channel.identity.id, settings)
                    });
                progress
            })
            .or_else(|| {
                paused_progress.map(|mut progress| {
                    progress.countdown_running = false;
                    progress
                })
            });
        (active, progress)
    }

    fn mining_state(
        &self,
        settings: &Settings,
        now: DateTime<Utc>,
        active: Option<&Drop>,
        has_wanted_items: bool,
    ) -> MiningState {
        if settings.mining_paused {
            MiningState::Paused
        } else if self.watch_source == Source::Streamers {
            MiningState::Watching
        } else if self.manual.is_some() {
            if self.watching.is_some() {
                MiningState::ManualWatching
            } else {
                MiningState::ManualOffline
            }
        } else if let Some(drop) = active {
            if drop.confirmed_minutes >= drop.required_minutes {
                MiningState::AwaitingClaim
            } else if drop.confirmed_at.is_none() {
                MiningState::AwaitingProgress
            } else {
                MiningState::Watching
            }
        } else if !self.streamers.is_empty() && self.watching.is_none() {
            if self.refresh_streamers.is_empty() {
                MiningState::WaitingChannel
            } else {
                MiningState::Discovering
            }
        } else if settings.watchtime() {
            MiningState::NoSelection
        } else if self
            .campaigns
            .iter()
            .any(|campaign| campaign.needs_claim_refresh(now))
        {
            MiningState::AwaitingClaim
        } else if !self.has_mining_selection(settings, now) {
            MiningState::NoSelection
        } else if self.watching.is_some() {
            MiningState::AwaitingProgress
        } else if self.status.checked_at.is_none() {
            MiningState::Discovering
        } else if has_wanted_items {
            MiningState::WaitingChannel
        } else {
            MiningState::NoRewards
        }
    }

    fn manual_mode(&self, now: DateTime<Utc>) -> ManualMode {
        let mut manual = self
            .manual
            .map(|manual| {
                let channel = self
                    .channels
                    .iter()
                    .find(|c| c.identity.id == manual.channel);
                ManualMode {
                    active: true,
                    game_name: channel
                        .and_then(|c| c.game.as_ref())
                        .map(|g| g.name.clone()),
                    channel_name: channel.map(|c| c.identity.name.clone()),
                    channel_id: channel.map(|c| c.identity.id),
                    expires_at: manual.expires_at.map(|at| {
                        now + chrono::Duration::from_std(
                            at.saturating_duration_since(Instant::now()),
                        )
                        .unwrap()
                    }),
                    ..ManualMode::default()
                }
            })
            .unwrap_or_default();
        manual.pending_channel = self.manual_pending.clone();
        manual.error = self.manual_error.clone();
        manual
    }
}
