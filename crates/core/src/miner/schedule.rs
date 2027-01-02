use super::*;

impl Mining {
    pub(super) async fn schedule(&mut self, settings: &Settings) {
        let now = Instant::now();
        self.schedule_streamers(now);
        let wall = Utc::now();
        self.check_progress_refresh(settings, now, wall);
        self.schedule_lookup();

        // Claims, progress polls and beacons share a slot. Discovery can run alongside them.
        if self.watch_slot_free() {
            if settings.auto_claim_drops && self.schedule_claim(settings, now, wall).await {
                return;
            }
            // A claim-journal read can also overlap a pause or selection change.
            let app = self.app.clone();
            let current = app.settings.read().await;
            if *current == *settings && self.schedule_watch(settings, now) {
                return;
            }
        }
        if self.schedule_channel_update(now) {
            return;
        }
        self.schedule_discovery(settings, now).await;
    }

    fn watch_slot_free(&self) -> bool {
        ![JobKind::Claim, JobKind::Watch, JobKind::Poll]
            .iter()
            .any(|kind| self.busy.contains(kind))
    }

    pub(super) fn schedule_during_backoff(&mut self, settings: &Settings) {
        let now = Instant::now();
        self.schedule_streamers(now);
        // A directory failure must not starve a saved watch. The usual beacon
        // interval and the shared claim/watch slot still apply.
        if self.watch_source == Source::Streamers && self.watch_slot_free() {
            self.schedule_watch(settings, now);
        }
    }

    fn check_progress_refresh(
        &mut self,
        settings: &Settings,
        now: Instant,
        wall: chrono::DateTime<Utc>,
    ) {
        if !settings.watchtime()
            && settings.skip_insufficient_time
            && !settings.mining_paused
            && self.manual.is_none()
            && now >= self.next_time_check
            && now >= self.next_progress_refresh
        {
            self.next_time_check = now + Duration::from_secs(30);
            if self
                .campaigns
                .iter()
                .any(|c| c.active(wall) && c.mining_policy(settings, wall).needs_time_refresh)
            {
                self.request_progress_refresh();
            }
        }
        // Recheck disputed progress and missing claims even without a watchable channel.
        if now >= self.next_progress_refresh
            && self
                .campaigns
                .iter()
                .any(|c| c.needs_progress_refresh(wall))
        {
            self.request_progress_refresh();
        }
    }

    fn schedule_lookup(&mut self) {
        if !self.busy.contains(&JobKind::Manual)
            && let Some((login, revision)) = self.lookup.take()
        {
            let client = self.client.clone();
            self.spawn(JobKind::Manual, async move {
                let requested_at = Instant::now();
                let result =
                    tokio::time::timeout(Duration::from_secs(30), client.resolve_channel(&login))
                        .await
                        .unwrap_or(Err(TwitchError::Network));
                Job::Manual {
                    revision,
                    requested_at,
                    result: Box::new(result),
                }
            });
        }
    }

    fn schedule_watch(&mut self, settings: &Settings, now: Instant) -> bool {
        if !self.watch_paused(settings)
            && let Some(channel) = self.watching
        {
            if self
                .claim_wait
                .as_ref()
                .is_some_and(|(_, due, _)| now >= *due)
                || self.poll_at.is_some_and(|at| now >= at)
            {
                self.poll_at = None;
                if self.claim_wait.is_some()
                    || self.last_progress.as_ref().is_none_or(|(id, at)| {
                        now.duration_since(*at) >= WATCH_INTERVAL
                            || !self.progress_eligible(id, channel, settings)
                    })
                {
                    let client = self.client.clone();
                    self.spawn(JobKind::Poll, async move {
                        Job::Poll {
                            channel,
                            requested_at: Instant::now(),
                            result: client.current_drop(channel).await,
                        }
                    });
                    return true;
                }
            }
            if self.claim_wait.is_none()
                && now >= self.next_watch
                && let Some(mut channel) = self.watch_channel(settings).cloned()
            {
                self.next_watch = now + WATCH_INTERVAL;
                let client = self.client.clone();
                let requested_at = now;
                self.spawn(JobKind::Watch, async move {
                    let result = client.send_watch(&mut channel, Utc::now()).await;
                    Job::Watch {
                        channel: Box::new(channel),
                        result,
                        requested_at,
                        at: Instant::now(),
                    }
                });
                return true;
            }
        }
        false
    }

    fn schedule_streamers(&mut self, now: Instant) {
        // Live checks and directory discovery must make progress independently.
        if now >= self.next_streamer_check {
            self.next_streamer_check = now + STREAMER_CHECK_INTERVAL;
            for channel in &self.streamers {
                self.refresh_streamers
                    .entry(channel.identity.id)
                    .or_insert(now);
            }
        }
        if self.busy.contains(&JobKind::Streamers) || self.refresh_streamers.is_empty() {
            return;
        }
        let mut updates: Vec<_> = self
            .streamers
            .iter()
            .filter(|c| {
                self.refresh_streamers
                    .get(&c.identity.id)
                    .is_some_and(|at| now >= *at)
            })
            .collect();
        if updates.is_empty() {
            return;
        }
        // Stable ties retain saved order, and retries wait behind older checks.
        updates.sort_by_key(|c| self.refresh_streamers[&c.identity.id]);
        let updates: Vec<_> = updates
            .into_iter()
            .take(crate::twitch::channels::STREAMER_BATCH)
            .cloned()
            .collect();
        let client = self.client.clone();
        self.spawn(JobKind::Streamers, async move {
            let result =
                tokio::time::timeout(Duration::from_secs(30), client.streamer_updates(&updates))
                    .await
                    .unwrap_or(Err(TwitchError::Network));
            Job::Streamers {
                ids: updates.iter().map(|c| c.identity.id).collect(),
                requested_at: now,
                result,
            }
        });
    }

    fn schedule_channel_update(&mut self, now: Instant) -> bool {
        if self.busy.contains(&JobKind::Update) || self.refresh_channels.is_empty() {
            return false;
        }
        let manual_update = self
            .manual
            .map(|manual| manual.channel)
            .filter(|id| self.refresh_channels.get(id).is_some_and(|at| now >= *at));
        let mut updates: Vec<_> = self
            .channels
            .iter()
            .filter(|c| {
                manual_update.is_none_or(|id| c.identity.id == id)
                    && self
                        .refresh_channels
                        .get(&c.identity.id)
                        .is_some_and(|at| now >= *at)
            })
            .cloned()
            .collect();
        if !updates.is_empty() {
            let client = self.client.clone();
            self.spawn(JobKind::Update, async move {
                let requested_at = Instant::now();
                let result = if manual_update.is_some() {
                    client.update_manual_channel(&mut updates[0]).await
                } else {
                    client.update_channels(&mut updates).await
                }
                .map(|()| updates);
                Job::Update {
                    result,
                    requested_at,
                }
            });
            return true;
        }
        false
    }

    async fn schedule_discovery(&mut self, settings: &Settings, now: Instant) {
        if [JobKind::Inventory, JobKind::Channels, JobKind::Notification]
            .iter()
            .any(|kind| self.busy.contains(kind))
            || (!settings.watchtime() && self.busy.contains(&JobKind::Update))
        {
            return;
        }
        if self.refresh || now >= self.next_refresh {
            self.refresh = false;
            self.next_progress_refresh = now + Duration::from_secs(60);
            let (refresh_sequence, _) = self.app.begin_inventory_refresh().await;
            let client = self.client.clone();
            self.app
                .status(message("gui.status.fetching_inventory", &[]))
                .await;
            self.spawn(JobKind::Inventory, async move {
                let requested_at = Utc::now();
                Job::Inventory {
                    result: client.inventory().await,
                    requested_at,
                    refresh_sequence,
                }
            });
            return;
        }
        if self.channels_dirty && !settings.watchtime() {
            self.channels_dirty = false;
            let client = self.client.clone();
            let campaigns = self.campaigns.clone();
            let settings = settings.clone();
            let pinned = self
                .manual
                .map(|manual| manual.channel)
                .or(self.watching.filter(|_| self.watch_source == Source::Drops));
            let current = self
                .channels
                .iter()
                .find(|c| Some(c.identity.id) == pinned)
                .cloned();
            self.app.status(message("gui.status.gathering", &[])).await;
            self.spawn(JobKind::Channels, async move {
                Job::Channels {
                    requested_at: Instant::now(),
                    result: client
                        .channels(&campaigns, &settings, current.as_ref())
                        .await,
                }
            });
            return;
        }
        let auto_claim_drops = self.app.settings.read().await.auto_claim_drops;
        if auto_claim_drops && let Some(id) = self.notifications.iter().next().cloned() {
            self.notifications.remove(&id);
            let client = self.client.clone();
            self.spawn(JobKind::Notification, async move {
                Job::Notification(client.delete_notification(&id).await)
            });
        }
    }
}
