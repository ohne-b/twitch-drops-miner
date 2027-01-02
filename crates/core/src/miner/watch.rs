use super::*;
use crate::config::MiningPriorityMode;

pub(super) struct WatchProgress {
    drop_id: String,
    minutes: u32,
    unchanged: u8,
}

impl Mining {
    // Successful beacons and fresh timestamps can mask a stuck Twitch counter.
    // Sample once per acknowledged watch, independent of poll and PubSub frequency.
    pub(super) fn check_watch_progress(&mut self, channel: u64, settings: &Settings) {
        let Some((_, drop)) = self.active_drop(settings, Utc::now()).filter(|(c, d)| {
            self.manual.is_none() && d.confirmed_at.is_some() && c.prerequisites_met(d)
        }) else {
            self.watch_progress = None;
            return;
        };
        let unchanged = self
            .watch_progress
            .as_ref()
            .filter(|p| p.drop_id == drop.id && p.minutes == drop.confirmed_minutes)
            .map_or(0, |p| p.unchanged + 1);
        if unchanged < 5 {
            self.watch_progress = Some(WatchProgress {
                drop_id: drop.id.clone(),
                minutes: drop.confirmed_minutes,
                unchanged,
            });
            return;
        }

        tracing::warn!(
            channel,
            "No progress after five watch intervals; refreshing and reselecting"
        );
        self.watch_progress = None;
        self.refresh = true;
        self.channels_dirty = true;
        let now = Instant::now();
        self.avoided.insert(channel, now + FAILED_CHANNEL_COOLDOWN);
        // Even a sole eligible stream gets a fresh beacon address.
        self.set_beacon_url(channel, None, now);
    }

    pub(super) fn watch_paused(&self, settings: &Settings) -> bool {
        settings.mining_paused || self.pause_revision != settings.pause_revision
    }

    pub(super) fn watch_channel(&self, settings: &Settings) -> Option<&Channel> {
        if self.watch_paused(settings) || self.claim_wait.is_some() {
            return None;
        }
        let channel = self.watched_channel().filter(|channel| channel.online())?;
        let eligible = if self.watch_source == Source::Streamers {
            settings.saved_streamers().iter().any(|saved| {
                saved.id == channel.identity.id && saved.login == channel.identity.login
            })
        } else if let Some(manual) = self.manual {
            manual.channel == channel.identity.id
                && manual.expires_at.is_none_or(|at| Instant::now() < at)
        } else {
            self.campaigns
                .iter()
                .any(|campaign| campaign.can_watch(channel, settings, Utc::now()))
        };
        eligible.then_some(channel)
    }

    pub(super) fn schedule_playback(&mut self, settings: &Settings) {
        if self.busy.contains(&JobKind::Playback) || Instant::now() < self.next_playback {
            return;
        }
        let Some(channel) = self.watch_channel(settings) else {
            return;
        };
        let Some(mut state) = self
            .playback
            .as_ref()
            .filter(|p| p.matches(channel))
            .cloned()
            .or_else(|| Playback::new(channel))
        else {
            return;
        };
        self.playback = Some(state.clone());
        let cancel = self.client.http.cancel.child_token();
        self.playback_cancel = Some(cancel.clone());
        let client = self.client.clone();
        let requested_at = Instant::now();
        self.next_playback = requested_at + POLL_INTERVAL;
        self.spawn(JobKind::Playback, async move {
            let result = tokio::select! {biased;
                _ = cancel.cancelled() => Err(TwitchError::Cancelled),
                result = state.poll(&client) => result,
            };
            Job::Playback {
                state: Box::new(state),
                requested_at,
                cancel,
                result,
            }
        });
    }

    pub(super) async fn event(&mut self, event: Event) -> Result<(), TwitchError> {
        match event {
            Event::Unauthorized => return Err(TwitchError::Unauthorized),
            Event::Progress { id, minutes } => {
                let settings = self.app.settings.read().await.clone();
                self.confirm(&id, minutes, &settings);
            }
            Event::Claim { id, instance } => {
                if let Some(drop) = self
                    .campaigns
                    .iter_mut()
                    .flat_map(|c| &mut c.drops)
                    .find(|d| d.id == id)
                {
                    drop.claim_id = Some(instance);
                    self.claim_retry.remove(&id);
                } else {
                    self.refresh = true;
                }
            }
            Event::Notification(id) => {
                self.refresh = true;
                if self.notifications.len() < 256 {
                    self.notifications.insert(id);
                }
            }
            Event::Offline(id) | Event::Changed(id) | Event::StreamUp(id) => {
                let now = Instant::now();
                self.channel_events.insert(id, now);
                if !matches!(event, Event::Changed(_)) {
                    self.beacon_events.insert(id, now);
                }
                for (channels, refresh, saved) in [
                    (&mut self.channels, &mut self.refresh_channels, false),
                    (&mut self.streamers, &mut self.refresh_streamers, true),
                ] {
                    let Some(channel) = channels.iter_mut().find(|c| c.identity.id == id) else {
                        continue;
                    };
                    // A category edit needs fresh Drops eligibility but does not end
                    // a saved broadcast. A new stream always needs a new identity.
                    if !saved || !matches!(event, Event::Changed(_)) {
                        channel.broadcast_id = None;
                        channel.drops_enabled = false;
                        channel.beacon_url = None;
                        channel.game = None;
                    }
                    self.publish = true;
                    if matches!(event, Event::Offline(_)) {
                        channel.viewers = None;
                        refresh.remove(&id);
                    } else {
                        refresh.insert(id, now + CHANNEL_DELAY);
                    }
                }
            }
            Event::Viewers { id, count } => {
                let now = Instant::now();
                self.viewer_events.insert(id, now);
                let mut live = false;
                for (channels, refresh) in [
                    (&mut self.channels, &mut self.refresh_channels),
                    (&mut self.streamers, &mut self.refresh_streamers),
                ] {
                    if let Some(channel) = channels.iter_mut().find(|c| c.identity.id == id) {
                        if channel.online() {
                            channel.viewers = Some(count);
                            live = true;
                        } else {
                            refresh.entry(id).or_insert(now + CHANNEL_DELAY);
                        }
                    }
                }
                if live
                    && let Some(channel) = self
                        .app
                        .snapshot
                        .write()
                        .await
                        .channels
                        .iter_mut()
                        .find(|c| c.id == id)
                {
                    channel.viewers = Some(count);
                }
            }
        }
        Ok(())
    }

    pub(super) fn confirm(&mut self, id: &str, minutes: u32, settings: &Settings) -> bool {
        // A successor can finish before its prerequisite claim arrives. Match
        // the watch before completion removes the reward from consideration.
        let matched_watch = self
            .watching
            .is_some_and(|channel| self.matching_drop(id, channel, settings).is_some());
        let truncated = self.discovery_may_be_truncated();
        if let Some((campaign, index)) = self
            .campaigns
            .iter_mut()
            .find_map(|c| c.drops.iter().position(|d| d.id == id).map(|i| (c, i)))
        {
            let now = Utc::now();
            let previous_priority = truncated.then(|| campaign.mining_priority(settings, now));
            let stalled = campaign.drops[index].estimated_minutes >= MAX_ESTIMATED_MINUTES;
            let was_ineligible =
                (stalled || settings.skip_insufficient_time) && !campaign.can_mine(settings, now);
            let drop = &mut campaign.drops[index];
            // Delayed progress cannot undo confirmed completion or restore an old card.
            let minutes = minutes.min(drop.required_minutes);
            let previous_report = drop
                .reported_minutes
                .unwrap_or_default()
                .max(drop.confirmed_minutes);
            if minutes < previous_report {
                return false;
            }
            let advanced = minutes > previous_report;
            let previous_minutes = drop.confirmed_minutes;
            if !drop.progress_disputed {
                drop.confirm(minutes, now);
            }
            drop.reported_minutes = (!drop.claimed).then_some(minutes);
            drop.estimated_minutes = 0;
            let disputed = drop.progress_disputed;
            let completed = !drop.claimed
                && drop.watch_reward()
                && drop.confirmed_minutes >= drop.required_minutes;
            // Even unchanged minutes clear a stalled estimate. Discovery may
            // have omitted the game entirely while it was ineligible.
            if (stalled || drop.confirmed_minutes != previous_minutes)
                && (previous_priority
                    .is_some_and(|rank| rank != campaign.mining_priority(settings, now))
                    || was_ineligible && campaign.can_mine(settings, now))
            {
                self.channels_dirty = true;
            }
            let reported = self
                .watching
                .and_then(|channel| self.reported_drop(id, channel, settings));
            let blocked = reported.is_some_and(|(c, d)| !c.prerequisites_met(d));
            let new_report = reported.is_some() && (advanced || self.last_progress.is_none());
            let completed_here = completed && matched_watch;
            // A parallel reward can finish without replacing the displayed reward
            // or postponing its next poll. Older replies are still obsolete.
            if new_report || completed_here {
                self.progress_updated = Instant::now();
                let keep_current = self.last_progress.as_ref().is_some_and(|(current, _)| {
                    if completed_here {
                        return current != id;
                    }
                    // A late predecessor report cannot displace its successor.
                    self.watching
                        .and_then(|channel| self.reported_drop(current, channel, settings))
                        .is_some_and(|(c, d)| c.is_prerequisite(id, d))
                });
                if !keep_current {
                    self.last_progress = Some((id.to_owned(), self.progress_updated));
                }
            }
            if completed || blocked || disputed {
                self.request_progress_refresh();
            }
            self.publish = true;
            true
        } else {
            self.request_progress_refresh();
            false
        }
    }

    pub(super) fn request_progress_refresh(&mut self) {
        // Unknown rewards, disputed progress and completion need account inventory evidence.
        if Instant::now() >= self.next_progress_refresh {
            self.next_progress_refresh = Instant::now() + Duration::from_secs(60);
            self.refresh = true;
        }
    }

    pub(super) fn progress_eligible(&self, id: &str, channel: u64, settings: &Settings) -> bool {
        let now = Utc::now();
        self.reported_drop(id, channel, settings)
            .is_some_and(|(c, d)| {
                self.manual.is_some()
                    || c.drop_eligible(
                        d,
                        &c.mining_policy(settings, now),
                        now,
                        now + chrono::Duration::nanoseconds(1),
                    )
            })
    }

    pub(super) fn reported_drop(
        &self,
        id: &str,
        channel: u64,
        settings: &Settings,
    ) -> Option<(&Campaign, &Drop)> {
        // Actual successor progress can precede local prerequisite claim evidence.
        self.matching_drop(id, channel, settings)
            .filter(|(c, d)| d.confirmed_minutes > 0 || c.prerequisites_met(d))
    }

    fn matching_drop(
        &self,
        id: &str,
        channel: u64,
        settings: &Settings,
    ) -> Option<(&Campaign, &Drop)> {
        let now = Utc::now();
        if settings.watchtime() || self.watch_source == Source::Streamers {
            return None;
        }
        let channel = self.channels.iter().find(|c| c.identity.id == channel)?;
        self.campaigns
            .iter()
            .filter(|c| c.active(now) && c.matches_channel(channel))
            .find_map(|c| {
                c.drops
                    .iter()
                    .find(|d| {
                        d.id == id
                            && !d.claimed
                            && d.confirmed_minutes < d.required_minutes
                            && d.starts_at <= now
                            && now < d.ends_at
                            && if self.manual.is_some() {
                                c.prerequisites_met(d)
                            } else {
                                c.mining_policy(settings, now).mineable.contains(id)
                            }
                    })
                    .map(|d| (c, d))
            })
    }

    pub(super) async fn reselect(&mut self, settings: &Settings) {
        let now = Utc::now();
        if self.paused != settings.mining_paused || self.pause_revision != settings.pause_revision {
            self.pause_revision = settings.pause_revision;
            self.cancel_watch();
            self.cancel_poll();
            // Fence completed requests from before this pause/resume transition.
            self.watch_started = Instant::now();
            self.watch_progress = None;
            if let Some(channel) = self.watching {
                self.beacon_events.insert(channel, self.watch_started);
            }
            self.poll_at = None;
            self.claim_wait = None;
            self.watch_failures = 0;
            self.next_watch = Instant::now();
            self.next_playback = Instant::now();
            self.publish = true;
        }
        if self.paused != settings.mining_paused {
            self.paused = settings.mining_paused;
            let key = if self.paused {
                "status.paused"
            } else {
                "status.resumed"
            };
            self.app.status(message(key, &[])).await;
            self.app.activity(key, &[]).await;
        }
        if self
            .manual
            .is_some_and(|manual| manual.expires_at.is_some_and(|at| Instant::now() >= at))
        {
            self.manual = None;
            self.publish = true;
        }
        let checked_at = Instant::now();
        self.avoided.retain(|_, until| checked_at < *until);
        let selection = ChannelSources {
            drops: &self.channels,
            streamers: &self.streamers,
        }
        .select(
            &self.campaigns,
            settings,
            now,
            self.watching,
            self.manual.map(|manual| manual.channel),
            |id| self.avoided.contains_key(&id),
        );
        let next = selection.map(|(channel, _)| channel.identity.id);
        let broadcast = selection.and_then(|(channel, _)| channel.broadcast_id.as_ref());
        let changed_broadcast = next != self.watching || broadcast != self.watch_broadcast.as_ref();
        let source = selection.map_or(Source::Drops, |(_, source)| source);
        if settings.watchtime() || source == Source::Streamers {
            // A late claim receipt stays durable but cannot gate a saved watch.
            self.claim_wait = None;
            self.poll_at = None;
        }
        if changed_broadcast || source != self.watch_source {
            let automatic_drops = next != self.watching
                && self.watch_source == Source::Drops
                && source == Source::Drops
                && self.manual.is_none();
            if changed_broadcast {
                self.watch_broadcast = broadcast.cloned();
                self.reset_broadcast();
            } else {
                // The same broadcast can gain or lose an eligible Drop. Keep
                // playback and beacon cadence, but retire its old progress poll.
                self.reset_progress();
            }
            self.watching = next;
            self.watch_source = source;
            if changed_broadcast
                && (!automatic_drops || settings.mining_priority_mode != MiningPriorityMode::Smart)
            {
                self.next_watch = self.watch_started;
            }
            self.publish = true;
            if !settings.mining_paused
                && let Some(channel) = self.watched_channel()
            {
                let status = message("status.watching", &[("channel", &channel.identity.name)]);
                self.app.status(status.clone()).await;
                let mut event = crate::app::activity::ActivityEvent::new(
                    "status.watching",
                    crate::app::activity::Category::Mining,
                    crate::app::activity::Severity::Info,
                    &[("channel", &channel.identity.name)],
                );
                event.channel_id = Some(channel.identity.id);
                self.app.record_activity(event).await;
            }
        }
    }

    pub(super) fn reset_broadcast(&mut self) {
        self.cancel_watch();
        self.playback = None;
        self.watch_started = Instant::now();
        self.reset_progress();
        self.next_playback = self.watch_started;
        self.watch_failures = 0;
    }

    pub(super) fn cancel_poll(&mut self) {
        self.poll_cancel.cancel();
        self.poll_cancel = CancellationToken::new();
    }

    fn reset_progress(&mut self) {
        self.cancel_poll();
        self.progress_started = Instant::now();
        self.watch_progress = None;
        self.poll_at = None;
        self.last_progress = None;
        self.claim_wait = None;
    }

    pub(super) fn cancel_watch(&self) {
        if let Some(cancel) = &self.playback_cancel {
            cancel.cancel();
        }
        if let Some(watch) = &self.watch_abort {
            watch.abort();
        }
    }

    pub(super) fn accept_beacon(
        &mut self,
        channel: Channel,
        requested_at: Instant,
        at: Instant,
    ) -> bool {
        let id = channel.identity.id;
        if self.watching != Some(id)
            || requested_at < self.watch_started
            || self
                .beacon_events
                .get(&id)
                .is_some_and(|event| *event > requested_at)
            || self
                .watched_channel()
                .is_none_or(|current| current.broadcast_id != channel.broadcast_id)
        {
            return false;
        }
        self.set_beacon_url(id, channel.beacon_url, at);
        true
    }

    fn set_beacon_url(&mut self, id: u64, url: Option<url::Url>, at: Instant) {
        // A watch can switch roles mid-request. Both rows own the same broadcast's cache.
        for row in self.channels.iter_mut().chain(&mut self.streamers) {
            if row.identity.id == id
                && row.broadcast_id == self.watch_broadcast
                && row.beacon_url != url
            {
                row.beacon_url.clone_from(&url);
            }
        }
        self.beacon_events.insert(id, at);
    }

    pub(super) fn watch_failed(&mut self, id: u64, now: Instant) -> bool {
        match self.watch_source {
            Source::Drops => &mut self.refresh_channels,
            Source::Streamers => &mut self.refresh_streamers,
        }
        .insert(id, now);
        self.watch_failures += 1;
        if self.watch_failures < 3 {
            return false;
        }
        tracing::warn!(
            failures = self.watch_failures,
            "Repeated watch failures; renewing Twitch connections"
        );
        if self.manual.is_none() {
            self.avoided.insert(id, now + FAILED_CHANNEL_COOLDOWN);
        }
        true
    }

    pub(super) fn apply_poll(
        &mut self,
        channel: u64,
        requested_at: Instant,
        current: Option<&(String, u32)>,
        settings: &Settings,
        now: Instant,
    ) -> bool {
        if self.watch_source == Source::Streamers
            || settings.watchtime()
            || self.seen.mode_revision != settings.mode_revision
            || self.watch_paused(settings)
            || self.watching != Some(channel)
            || requested_at < self.watch_started
            || requested_at < self.progress_started
            || requested_at < self.last_inventory
            || requested_at < self.progress_updated
            || self
                .channel_events
                .get(&channel)
                .is_some_and(|at| *at > requested_at)
        {
            return false;
        }
        let confirmed = current.is_some_and(|(id, minutes)| {
            let accepted = self.confirm(id, *minutes, settings);
            if accepted && self.reported_drop(id, channel, settings).is_some() {
                self.last_progress = Some((id.clone(), now));
            }
            accepted && self.progress_eligible(id, channel, settings)
        });
        if let Some((claimed, _, attempts)) = self.claim_wait.take() {
            if current.is_some_and(|(id, _)| id == &claimed) && attempts < 7 {
                self.claim_wait = Some((claimed, now + Duration::from_secs(2), attempts + 1));
            } else {
                self.next_watch = now;
            }
        } else if !confirmed && self.manual.is_none() {
            let watching = self.channels.iter().find(|c| c.identity.id == channel);
            for campaign in &mut self.campaigns {
                if watching.is_some_and(|c| campaign.can_watch(c, settings, Utc::now()))
                    && campaign.bump_estimates(settings, Utc::now())
                {
                    self.refresh = true;
                    self.channels_dirty = true;
                }
            }
            self.publish = true;
        }
        true
    }
}
