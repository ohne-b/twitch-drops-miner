use super::*;
use crate::twitch::channels::MAX_CHANNELS;

pub(super) struct BroadcastCheck {
    at: Instant,
    broadcast_id: Option<String>,
    // StreamInfo can confirm a live broadcast without reporting its game.
    game: Option<(Instant, u64)>,
}

enum BroadcastUpdate {
    Full,
    GameOnly,
    Stale,
}

impl BroadcastCheck {
    fn new(channel: &Channel, at: Instant) -> Self {
        Self {
            at,
            broadcast_id: channel.broadcast_id.clone(),
            game: channel.game_id().map(|id| (at, id)),
        }
    }

    fn record(&mut self, channel: &Channel, source: Source, at: Instant) -> BroadcastUpdate {
        if self.broadcast_id != channel.broadcast_id {
            if at < self.at {
                return BroadcastUpdate::Stale;
            }
            *self = Self::new(channel, at);
            return BroadcastUpdate::Full;
        }
        // A delayed Drops check can still verify the same broadcast and game.
        if let Some((observed, id)) = self.game
            && observed > at
        {
            return if source == Source::Drops && channel.game_id() == Some(id) {
                BroadcastUpdate::Full
            } else {
                BroadcastUpdate::Stale
            };
        }
        if let Some(id) = channel.game_id() {
            self.game = Some((at, id));
        }
        if source == Source::Streamers && at < self.at {
            return if channel.game.is_some() {
                BroadcastUpdate::GameOnly
            } else {
                BroadcastUpdate::Stale
            };
        }
        self.at = self.at.max(at);
        BroadcastUpdate::Full
    }
}

fn broadcast_key(channel: &Channel) -> (u64, String) {
    (
        channel.identity.id,
        channel.identity.login.to_ascii_lowercase(),
    )
}

impl Mining {
    pub(super) fn matches_streamers(&self, settings: &Settings) -> bool {
        self.streamers
            .iter()
            .map(|c| (c.identity.id, &c.identity.login))
            .eq(settings.saved_streamers().iter().map(|s| (s.id, &s.login)))
    }

    pub(super) fn watched_channel(&self) -> Option<&Channel> {
        let channels = match self.watch_source {
            Source::Drops => &self.channels,
            Source::Streamers => &self.streamers,
        };
        channels
            .iter()
            .find(|c| Some(c.identity.id) == self.watching)
    }

    pub(super) fn sync_channel_source(&mut self, settings: &Settings, pool: &PubSub) {
        let switched =
            self.mode != settings.mining_mode || self.seen.mode_revision != settings.mode_revision;
        if switched {
            self.channel_reads.cancel();
            self.channel_reads = CancellationToken::new();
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
        }
        if !switched && self.matches_streamers(settings) {
            return;
        }

        // A saved-list edit must not interrupt a concurrent directory, poll or manual lookup.
        self.streamer_reads.cancel();
        self.streamer_reads = CancellationToken::new();
        let mut known: HashMap<_, _> = self
            .streamers
            .drain(..)
            .map(|c| (c.identity.id, c))
            .collect();
        for streamer in settings.saved_streamers() {
            let channel = known
                .remove(&streamer.id)
                .filter(|c| c.identity.login == streamer.login)
                .unwrap_or_else(|| {
                    self.refresh_streamers.insert(streamer.id, Instant::now());
                    Channel::offline(streamer.clone(), false)
                });
            self.streamers.push(channel);
        }
        self.reconcile_subscriptions(pool);
        self.publish = true;
    }

    // A full directory may have dropped the new leader. In-flight discovery
    // still ranks streams using the campaign snapshot from before the change.
    pub(super) fn discovery_may_be_truncated(&self) -> bool {
        self.mode != MiningMode::Watchtime
            && (self.channels.len() >= MAX_CHANNELS || self.busy.contains(&JobKind::Channels))
    }

    pub(super) fn subscription_ids(&self) -> Vec<u64> {
        // Keep the active watch, then ranked discovery. Saved identities outside
        // the topic budget still receive the periodic batched live check.
        let mut seen = HashSet::new();
        self.manual
            .map(|manual| manual.channel)
            .or_else(|| self.watched_channel().map(|c| c.identity.id))
            .into_iter()
            .chain(
                self.channels
                    .iter()
                    .chain(&self.streamers)
                    .map(|c| c.identity.id),
            )
            .filter(|id| seen.insert(*id))
            .take(MAX_CHANNELS)
            .collect()
    }

    pub(super) fn subscribe_channels(&self, pool: &PubSub) {
        pool.set_channels(&self.subscription_ids());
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
        self.preserve_channel_events(&mut channels, requested_at, Source::Drops);
        // A directory can omit a channel that went live after the search
        // started. Keep its newer verification, or the row awaiting that check.
        let returned: HashSet<_> = channels.iter().map(|c| c.identity.id).collect();
        for current in &self.channels {
            let id = current.identity.id;
            if returned.contains(&id) {
                continue;
            }
            let manual = self.manual.is_some_and(|m| m.channel == id);
            let verified = current.online()
                && self
                    .channel_events
                    .get(&id)
                    .is_some_and(|at| *at > requested_at);
            let pending = self
                .refresh_channels
                .get(&id)
                .is_some_and(|due| *due > requested_at || self.busy.contains(&JobKind::Update));
            if !manual && !verified && !pending {
                continue;
            }
            if manual || self.watching == Some(id) {
                channels.insert(0, current.clone());
            } else {
                channels.push(current.clone());
            }
        }
        if channels.len() > MAX_CHANNELS {
            self.channels_dirty = true;
            channels.truncate(MAX_CHANNELS);
        }
        self.channels = channels;
        self.channels_loaded = true;
        self.apply_manual(&intent);
        self.reconcile_subscriptions(pool);
        self.publish = true;
    }

    fn reconcile_subscriptions(&mut self, pool: &PubSub) {
        let mut ids: HashSet<_> = self.channels.iter().map(|c| c.identity.id).collect();
        self.refresh_channels.retain(|id, _| ids.contains(id));
        let saved: HashMap<_, _> = self
            .streamers
            .iter()
            .map(|c| (c.identity.id, c.identity.login.as_str()))
            .collect();
        self.refresh_streamers
            .retain(|id, _| saved.contains_key(id));
        ids.extend(saved.keys().copied());
        // A pending directory or manual lookup can still return a removed
        // identity. Preserve its last verified broadcast as well as PubSub events.
        if ![JobKind::Channels, JobKind::Manual, JobKind::Update]
            .iter()
            .any(|kind| self.busy.contains(kind))
        {
            self.channel_events.retain(|id, _| ids.contains(id));
            self.broadcast_checks.retain(|(id, login), _| {
                saved
                    .get(id)
                    .is_some_and(|saved| saved.eq_ignore_ascii_case(login))
            });
        }
        self.beacon_events.retain(|id, _| ids.contains(id));
        self.viewer_events.retain(|id, _| ids.contains(id));
        self.subscribe_channels(pool);
    }

    pub(super) fn update_channels(
        &mut self,
        mut updated: Vec<Channel>,
        requested_at: Instant,
        source: Source,
        settings: &Settings,
    ) {
        // A directory or manual lookup can replace a login while its refresh
        // is in flight. Discard that result before touching either list or timer.
        let current = match source {
            Source::Drops => &self.channels,
            Source::Streamers => &self.streamers,
        };
        updated.retain(|row| current.iter().any(|c| c.identity.matches(&row.identity)));
        self.preserve_channel_events(&mut updated, requested_at, source);
        if source == Source::Streamers && !settings.watchtime() && !self.channels_dirty {
            self.channels_dirty = self.needs_directory_check(&updated, settings);
        }
        let (channels, refresh) = match source {
            Source::Drops => (&mut self.channels, &mut self.refresh_channels),
            Source::Streamers => (&mut self.streamers, &mut self.refresh_streamers),
        };
        for channel in updated {
            let id = channel.identity.id;
            if refresh.get(&id).is_some_and(|due| *due <= requested_at) {
                refresh.remove(&id);
            }
            if source == Source::Drops {
                if channel.online() {
                    self.channel_events
                        .entry(id)
                        .and_modify(|at| *at = (*at).max(requested_at))
                        .or_insert(requested_at);
                } else {
                    // A missing login can mean a rename. Fence older results for
                    // that login only, even when it isn't on the saved list.
                    self.broadcast_checks
                        .entry(broadcast_key(&channel))
                        .or_insert_with(|| BroadcastCheck::new(&channel, requested_at));
                }
            }
            if let Some(current) = channels.iter_mut().find(|c| c.identity.id == id) {
                *current = channel;
            }
        }
        self.publish = true;
    }

    // A direct refresh checks the listed login. If it is missing or outdated,
    // ask the directory to verify Drops before changing the watch.
    fn needs_directory_check(&self, updates: &[Channel], settings: &Settings) -> bool {
        let now = Utc::now();
        updates.iter().any(|channel| {
            channel.online()
                && self.streamers.iter().any(|saved| {
                    saved.identity.matches(&channel.identity)
                        && (saved.broadcast_id != channel.broadcast_id
                            || saved.game_id() != channel.game_id())
                })
                && !self
                    .channels
                    .iter()
                    .any(|c| c.identity.matches(&channel.identity))
                && self.campaigns.iter().any(|campaign| {
                    campaign.channel_eligible(channel, channel.game.is_none())
                        && campaign.can_mine(settings, now)
                })
        })
    }

    fn preserve_channel_events(
        &mut self,
        channels: &mut [Channel],
        requested_at: Instant,
        source: Source,
    ) {
        for channel in channels {
            let id = channel.identity.id;
            let stale = match source {
                Source::Drops => self
                    .channel_events
                    .get(&id)
                    .is_some_and(|at| *at > requested_at),
                // Offline removes the pending check. Stream-up schedules a newer check.
                Source::Streamers => self
                    .refresh_streamers
                    .get(&id)
                    .is_none_or(|due| *due > requested_at),
            } || !self.reconcile_broadcast(channel, source, requested_at);
            let current = match source {
                Source::Drops => &self.channels,
                Source::Streamers => &self.streamers,
            }
            .iter()
            .find(|c| c.identity.id == id);
            if stale {
                if let Some(current) = current {
                    *channel = current.clone();
                } else {
                    // Never promote a stale first lookup. If the newer check
                    // saw a replacement, request its full Drops metadata.
                    let replacement = self
                        .broadcast_checks
                        .get(&broadcast_key(channel))
                        .is_some_and(|check| {
                            check.broadcast_id.is_some()
                                && check.at > requested_at
                                && self
                                    .channel_events
                                    .get(&id)
                                    .is_none_or(|event| *event <= check.at)
                        });
                    *channel = Channel::offline(channel.identity.clone(), channel.acl_based);
                    if let Some(due) = self.refresh_streamers.get(&id) {
                        self.refresh_channels.insert(id, *due);
                    } else if replacement {
                        self.refresh_channels.insert(id, Instant::now());
                    }
                }
                continue;
            }
            let Some(current) = current else { continue };
            if source == Source::Drops
                && channel.online()
                && !current.identity.matches(&channel.identity)
            {
                // This verified rename supersedes the refresh for the old login.
                self.refresh_channels.remove(&id);
            }
            if channel.online()
                && self
                    .viewer_events
                    .get(&id)
                    .is_some_and(|at| *at > requested_at)
            {
                channel.viewers = current.viewers;
            }
            if current.broadcast_id != channel.broadcast_id
                && self.watch_source == source
                && self.watching == Some(id)
            {
                // A missed offline/online pair can replace the broadcast in place.
                self.reset_broadcast();
                if channel.online() {
                    self.next_watch = self.watch_started;
                }
            }
        }
    }

    fn reconcile_broadcast(&mut self, incoming: &mut Channel, source: Source, at: Instant) -> bool {
        let id = incoming.identity.id;
        // Only watch results own the beacon address. A metadata request can predate
        // an acknowledgement or invalidation, even on the first update of either list.
        incoming.beacon_url = self
            .channels
            .iter()
            .chain(&self.streamers)
            .find(|row| row.identity.id == id && row.broadcast_id == incoming.broadcast_id)
            .and_then(|row| row.beacon_url.clone());

        if self.streamers.is_empty() && self.broadcast_checks.is_empty() {
            return true;
        }
        let same_identity = |c: &&mut Channel| c.identity.matches(&incoming.identity);
        let key = broadcast_key(incoming);
        let saved = self.streamers.iter_mut().find(same_identity);
        if let Some(check) = self.broadcast_checks.get_mut(&key) {
            match check.record(incoming, source, at) {
                BroadcastUpdate::Stale => return false,
                BroadcastUpdate::GameOnly => {
                    // The newer direct check already settled Drops eligibility.
                    // Keep its broadcast and update only the saved watch's game.
                    let Some(saved) = saved.filter(|c| c.broadcast_id == incoming.broadcast_id)
                    else {
                        return false;
                    };
                    *incoming = Channel {
                        game: incoming.game.take(),
                        ..saved.clone()
                    };
                    return true;
                }
                BroadcastUpdate::Full => {}
            }
        } else if saved.is_some() {
            self.broadcast_checks
                .insert(key, BroadcastCheck::new(incoming, at));
        }
        let Some(saved) = saved else { return true };
        let changed = saved.broadcast_id != incoming.broadcast_id;
        match source {
            Source::Drops => {
                if changed || incoming.game.is_some() {
                    saved.game.clone_from(&incoming.game);
                }
                if changed {
                    saved.broadcast_id.clone_from(&incoming.broadcast_id);
                    saved.viewers = incoming.viewers;
                    saved.beacon_url.clone_from(&incoming.beacon_url);
                }
            }
            Source::Streamers => {
                if let Some(listed) = self.channels.iter_mut().find(same_identity)
                    && (listed.broadcast_id != incoming.broadcast_id
                        || incoming.game.is_some() && incoming.game_id() != listed.game_id())
                {
                    // A StreamInfo-only answer cannot certify Drops eligibility.
                    if listed.broadcast_id == incoming.broadcast_id {
                        listed.game.clone_from(&incoming.game);
                        listed.drops_enabled = false;
                    } else {
                        *listed = Channel::offline(listed.identity.clone(), listed.acl_based);
                    }
                    if incoming.online() {
                        // An older in-flight update must not consume this refresh.
                        self.refresh_channels
                            .entry(id)
                            .and_modify(|due| *due = (*due).max(at))
                            .or_insert(at);
                    }
                }
                if !changed && incoming.game.is_none() {
                    incoming.game.clone_from(&saved.game);
                }
            }
        }
        true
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
            self.reconcile_subscriptions(pool);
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
        self.preserve_channel_events(
            std::slice::from_mut(&mut resolved),
            requested_at,
            Source::Drops,
        );
        let id = resolved.identity.id;
        self.channels.retain(|c| c.identity.id != id);
        self.channels.insert(0, resolved);
        self.channels.truncate(MAX_CHANNELS);
        // A manual lookup supersedes older metadata. An acknowledgement for
        // the same broadcast still owns the next watch interval.
        self.channel_events.insert(id, Instant::now());
        self.manual = Some(ManualSelection::new(id, duration));
        self.channels_dirty = true;
        None
    }
}
