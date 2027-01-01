use super::*;
use crate::twitch::channels::MAX_CHANNELS;

impl Mining {
    pub(super) fn matches_streamers(&self, settings: &Settings) -> bool {
        self.channels_loaded
            && self
                .channels
                .iter()
                .map(|c| (c.identity.id, &c.identity.login))
                .eq(settings.streamers_to_watch.iter().map(|s| (s.id, &s.login)))
    }

    /// Watchtime subscribes to saved broadcasters, including offline ones. Reordering
    /// keeps live stream evidence and never depends on campaign discovery.
    pub(super) fn sync_channel_source(&mut self, settings: &Settings, pool: &PubSub) {
        let switched =
            self.mode != settings.mining_mode || self.seen.mode_revision != settings.mode_revision;
        if switched {
            self.poll_cancel.cancel();
            self.poll_cancel = CancellationToken::new();
            self.mode = settings.mining_mode;
            self.seen.mode_revision = settings.mode_revision;
            self.channels.clear();
            self.channels_loaded = false;
            self.channels_dirty = !settings.watchtime();
            self.manual = None;
            self.manual_pending = None;
            self.manual_error = None;
            self.lookup = None;
            self.refresh_channels.clear();
            self.next_retry = Instant::now();
            self.next_streamer_check = Instant::now() + STREAMER_CHECK_INTERVAL;
        }
        if settings.watchtime() {
            if self.matches_streamers(settings) {
                return;
            }
            let mut known: HashMap<_, _> = self
                .channels
                .drain(..)
                .map(|c| (c.identity.id, c))
                .collect();
            for streamer in &settings.streamers_to_watch {
                let channel = known
                    .remove(&streamer.id)
                    .filter(|c| c.identity.login == streamer.login)
                    .unwrap_or_else(|| {
                        self.refresh_channels.insert(streamer.id, Instant::now());
                        Channel::offline(streamer.clone(), false)
                    });
                self.channels.push(channel);
            }
            self.channels_loaded = true;
        } else if !switched {
            return;
        }
        self.channel_reads.cancel();
        self.channel_reads = CancellationToken::new();
        self.reconcile_subscriptions(pool);
        self.publish = true;
    }

    // A full directory may have dropped the new leader. In-flight discovery
    // still ranks streams using the campaign snapshot from before the change.
    pub(super) fn discovery_may_be_truncated(&self) -> bool {
        self.mode != MiningMode::Watchtime
            && (self.channels.len() >= MAX_CHANNELS || self.busy.contains(&JobKind::Channels))
    }

    pub(super) fn subscribe_channels(&self, pool: &PubSub) {
        let ids: Vec<_> = self
            .channels
            .iter()
            .map(|channel| channel.identity.id)
            .collect();
        pool.set_channels(&ids);
    }

    pub(super) fn replace_channels(
        &mut self,
        mut channels: Vec<Channel>,
        requested_at: Instant,
        pool: &PubSub,
    ) {
        let intent = self.intent.borrow().clone();
        // A clear may have arrived while this job was waiting for settings. Its old
        // directory must not consume a selection queued after the clear.
        if intent.clear != self.seen.clear {
            return;
        }
        self.preserve_channel_events(&mut channels, requested_at);
        if let Some(ManualSelection { channel: id, .. }) = self.manual
            && !channels.iter().any(|c| c.identity.id == id)
            && let Some(current) = self.channels.iter().find(|c| c.identity.id == id)
        {
            channels.insert(0, current.clone());
            channels.truncate(MAX_CHANNELS);
        }
        self.channels = channels;
        self.channels_loaded = true;
        self.apply_manual(&intent);
        self.reconcile_subscriptions(pool);
        self.publish = true;
    }

    fn reconcile_subscriptions(&mut self, pool: &PubSub) {
        let ids: HashSet<_> = self.channels.iter().map(|c| c.identity.id).collect();
        self.channel_events.retain(|id, _| ids.contains(id));
        self.beacon_events.retain(|id, _| ids.contains(id));
        self.viewer_events.retain(|id, _| ids.contains(id));
        self.refresh_channels.retain(|id, _| ids.contains(id));
        self.subscribe_channels(pool);
    }

    pub(super) fn update_channels(&mut self, mut updated: Vec<Channel>, requested_at: Instant) {
        self.preserve_channel_events(&mut updated, requested_at);
        for channel in updated {
            let id = channel.identity.id;
            if self
                .refresh_channels
                .get(&id)
                .is_some_and(|due| *due <= requested_at)
            {
                self.refresh_channels.remove(&id);
            }
            if let Some(current) = self.channels.iter_mut().find(|c| c.identity.id == id) {
                *current = channel;
                self.channel_events
                    .entry(id)
                    .and_modify(|at| *at = (*at).max(requested_at))
                    .or_insert(requested_at);
            }
        }
        self.publish = true;
    }

    fn preserve_channel_events(&mut self, channels: &mut [Channel], requested_at: Instant) {
        for channel in channels {
            let id = channel.identity.id;
            let Some(current) = self.channels.iter().find(|c| c.identity.id == id) else {
                continue;
            };
            if self
                .channel_events
                .get(&id)
                .is_some_and(|at| *at > requested_at)
            {
                *channel = current.clone();
                continue;
            }
            if channel.online()
                && self
                    .viewer_events
                    .get(&id)
                    .is_some_and(|at| *at > requested_at)
            {
                channel.viewers = current.viewers;
            }
            if current.broadcast_id == channel.broadcast_id {
                // Metadata refreshes must preserve both beacon acknowledgements and invalidations.
                channel.beacon_url.clone_from(&current.beacon_url);
            } else if self.watching == Some(id) {
                // A missed offline/online pair can replace the broadcast in place.
                self.reset_broadcast();
                if channel.online() {
                    self.next_watch = self.watch_started;
                }
            }
        }
    }

    pub(super) fn apply_manual(&mut self, intent: &Intent) {
        // A directory completion may see a new command before this worker has
        // synchronized its mode. Do not consume a selection from another revision.
        if self.mode == MiningMode::Watchtime
            || (intent.mode_revision != self.seen.mode_revision
                && !matches!(intent.target, WatchTarget::Automatic))
        {
            return;
        }
        if intent.manual_revision == self.seen.manual_revision
            || matches!(intent.target, WatchTarget::Channel(..)) && !self.channels_loaded
        {
            return;
        }
        self.lookup = None;
        self.manual_pending = None;
        self.manual_error = None;
        match &intent.target {
            WatchTarget::Automatic => self.manual = None,
            WatchTarget::Channel(id, duration) => {
                self.manual = self
                    .channels
                    .iter()
                    .find(|c| c.identity.id == *id)
                    .map(|_| ManualSelection::new(*id, *duration));
                if self.manual.is_none() {
                    self.manual_error = Some(message("gui.channels.not_found", &[]));
                }
            }
            WatchTarget::Login(login, _) => {
                // Keep the confirmed selection until the replacement resolves.
                self.lookup = Some((login.clone(), intent.manual_revision));
                self.manual_pending = Some(login.clone());
                self.next_retry = Instant::now();
            }
        }
        self.seen.manual_revision = intent.manual_revision;
        self.publish = true;
    }

    pub(super) fn complete_lookup(
        &mut self,
        revision: u64,
        requested_at: Instant,
        result: Result<Option<Channel>, TwitchError>,
        pool: &PubSub,
    ) -> Result<(), TwitchError> {
        if let Err(error @ (TwitchError::Unauthorized | TwitchError::Cancelled)) = result {
            return Err(error);
        }
        if self.client.http.cancel.is_cancelled() {
            return Err(TwitchError::Cancelled);
        }
        // Keep the intent stable until the lookup and its timer have been applied together.
        let receiver = self.intent.clone();
        let intent = receiver.borrow();
        if self.mode != MiningMode::Watchtime
            && intent.mode_revision == self.seen.mode_revision
            && intent.manual_revision == revision
            && let WatchTarget::Login(_, duration) = &intent.target
        {
            let error = self.finish_manual(result, requested_at, *duration);
            self.lookup = None;
            self.manual_pending = None;
            self.manual_error = error.map(|key| message(key, &[]));
            self.publish = true;
            self.subscribe_channels(pool);
        }
        Ok(())
    }

    pub(super) fn finish_manual(
        &mut self,
        result: Result<Option<Channel>, TwitchError>,
        requested_at: Instant,
        duration: Option<Duration>,
    ) -> Option<&'static str> {
        let mut resolved = match result {
            Ok(Some(resolved)) => resolved,
            Ok(None) => return Some("gui.channels.not_found"),
            Err(_) => return Some("gui.channels.lookup_failed"),
        };
        self.preserve_channel_events(std::slice::from_mut(&mut resolved), requested_at);
        let id = resolved.identity.id;
        self.channels.retain(|c| c.identity.id != id);
        self.channels.insert(0, resolved);
        self.channels.truncate(MAX_CHANNELS);
        self.channel_events.insert(id, Instant::now());
        self.beacon_events.insert(id, Instant::now());
        self.manual = Some(ManualSelection::new(id, duration));
        self.channels_dirty = true;
        None
    }
}
