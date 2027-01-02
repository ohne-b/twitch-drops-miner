mod channels;
mod claims;
mod inventory;
mod jobs;
mod projection;
mod schedule;
mod session;
mod watch;

use claims::ClaimOutcome;
use jobs::{CompletedJob, Job, JobKind};

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use chrono::Utc;
use tokio::{
    sync::{Mutex, Notify, mpsc, oneshot, watch::Receiver},
    task::{JoinHandle, JoinSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use crate::{
    app::{Application as App, Command, CommandRequest, message},
    config::{MiningMode, Settings},
    domain::{Campaign, Channel, Drop, MAX_ESTIMATED_MINUTES, wanted_items},
    dto::{InventoryStatus, Login, ManualMode, RefreshState},
    store::{ClaimJournal, PendingClaim},
    twitch::{
        Endpoints, TwitchClient, TwitchError, TwitchHttp,
        channels::{ChannelSources, Source},
        inventory::Inventory,
        oauth::{DeviceLogin, Session},
        playback::{POLL_INTERVAL, Playback},
        pubsub::{Event, PubSub},
    },
};

const WATCH_INTERVAL: Duration = Duration::from_secs(59);
const PROGRESS_DELAY: Duration = Duration::from_secs(20);
const STREAMER_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);
const CHANNEL_DELAY: Duration = Duration::from_secs(2);
const FAILED_CHANNEL_COOLDOWN: Duration = Duration::from_secs(600);

#[cfg(test)]
mod tests;

#[derive(Clone, Default)]
struct Intent {
    refresh: u64,
    clear: u64,
    settings: u64,
    manual_revision: u64,
    mode_revision: u64,
    target: WatchTarget,
}

#[derive(Clone, Default)]
enum WatchTarget {
    #[default]
    Automatic,
    Channel(u64, Option<Duration>),
    Login(String, Option<Duration>),
}

impl Intent {
    fn request_refresh(&mut self, clear_cache: bool) {
        self.refresh = self.refresh.wrapping_add(1);
        if clear_cache {
            self.clear = self.clear.wrapping_add(1);
            // Watch receivers can see several commands at once. Supersede only selections
            // made before the clear, including lookups the worker has not started yet.
            self.select(WatchTarget::Automatic);
        }
    }

    fn select(&mut self, target: WatchTarget) {
        self.target = target;
        self.manual_revision = self.manual_revision.wrapping_add(1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ManualSelection {
    channel: u64,
    expires_at: Option<Instant>,
}
impl ManualSelection {
    fn new(channel: u64, duration: Option<Duration>) -> Self {
        Self {
            channel,
            expires_at: duration.map(|duration| Instant::now() + duration),
        }
    }
}

struct Generation {
    cancel: CancellationToken,
    confirmed: Arc<Notify>,
    retry: Arc<Notify>,
    task: JoinHandle<Result<(), TwitchError>>,
}

#[derive(Default)]
struct Resume {
    mode: MiningMode,
    manual: Option<ManualSelection>,
    channel: Option<Channel>,
    lookup: Option<(String, u64)>,
    seen: Intent,
    user_id: Option<u64>,
    disputed_campaigns: Vec<Campaign>,
    avoided: HashMap<u64, Instant>,
}

pub struct Miner {
    app: Arc<App>,
    commands: mpsc::Receiver<CommandRequest>,
    endpoints: Endpoints,
}

struct Mining {
    app: Arc<App>,
    client: TwitchClient,
    journal: Arc<Mutex<ClaimJournal>>,
    intent: Receiver<Intent>,
    seen: Intent,
    events: mpsc::Receiver<Event>,
    campaigns: Vec<Campaign>,
    channels: Vec<Channel>,
    streamers: Vec<Channel>,
    refresh_streamers: HashMap<u64, Instant>,
    streamer_reads: CancellationToken,
    channels_loaded: bool,
    mode: MiningMode,
    channel_reads: CancellationToken,
    status: InventoryStatus,
    watching: Option<u64>,
    watch_source: Source,
    watch_broadcast: Option<String>,
    progress_started: Instant,
    progress_updated: Instant,
    poll_cancel: CancellationToken,
    paused: bool,
    pause_revision: u64,
    watch_started: Instant,
    manual: Option<ManualSelection>,
    lookup: Option<(String, u64)>,
    manual_pending: Option<String>,
    manual_error: Option<String>,
    jobs: JoinSet<CompletedJob>,
    busy: HashSet<JobKind>,
    watch_abort: Option<tokio::task::AbortHandle>,
    playback_cancel: Option<CancellationToken>,
    playback: Option<Playback>,
    next_playback: Instant,
    watch_failures: u8,
    watch_progress: Option<watch::WatchProgress>,
    epoch: u64,
    refresh: bool,
    channels_dirty: bool,
    publish: bool,
    next_refresh: Instant,
    next_streamer_check: Instant,
    next_watch: Instant,
    poll_at: Option<Instant>,
    last_progress: Option<(String, Instant)>,
    next_retry: Instant,
    refresh_channels: HashMap<u64, Instant>,
    channel_events: HashMap<u64, Instant>,
    broadcast_checks: HashMap<(u64, String), channels::BroadcastCheck>,
    beacon_events: HashMap<u64, Instant>,
    viewer_events: HashMap<u64, Instant>,
    notifications: HashSet<String>,
    claim_retry: HashMap<String, Instant>,
    claim_wait: Option<(String, Instant, u8)>,
    last_inventory: Instant,
    next_progress_refresh: Instant,
    next_time_check: Instant,
    next_transition: Option<chrono::DateTime<Utc>>,
    pending_claims: Vec<PendingClaim>,
    rejected_account_ids: HashSet<String>,
    // Streams whose watches kept failing; automatic selection prefers any other until then.
    avoided: HashMap<u64, Instant>,
    unclaimed_inventory: HashMap<String, chrono::DateTime<Utc>>,
}
impl Mining {
    fn restore(&mut self, saved: &Resume) {
        if saved.user_id == Some(self.client.user_id) {
            self.avoided = saved.avoided.clone();
            for campaign in &saved.disputed_campaigns {
                if !self.campaigns.iter().any(|c| c.id == campaign.id) {
                    self.campaigns.push(campaign.clone());
                }
            }
        }
        self.mode = saved.mode;
        self.manual = saved.manual;
        self.seen = saved.seen.clone();
        self.lookup = saved.lookup.clone();
        self.manual_pending = saved.lookup.as_ref().map(|(login, _)| login.clone());
        if let Some(extra) = &saved.channel {
            // Keep identity, but require fresh stream
            // eligibility in this network generation before watching again.
            self.channels
                .push(Channel::offline(extra.identity.clone(), extra.acl_based));
            self.refresh_channels
                .insert(extra.identity.id, Instant::now());
        }
    }

    fn resume(&self) -> Resume {
        let manual = self.manual;
        Resume {
            mode: self.mode,
            user_id: Some(self.client.user_id),
            disputed_campaigns: self
                .campaigns
                .iter()
                .filter(|c| {
                    c.needs_progress_refresh(Utc::now())
                        && c.drops.iter().any(|d| d.progress_disputed)
                })
                .cloned()
                .collect(),
            manual,
            channel: manual.and_then(|manual| {
                self.channels
                    .iter()
                    .find(|c| c.identity.id == manual.channel)
                    .cloned()
            }),
            lookup: self
                .manual_pending
                .as_ref()
                .map(|login| (login.clone(), self.seen.manual_revision)),
            seen: self.seen.clone(),
            avoided: self.avoided.clone(),
        }
    }
    fn new(
        app: Arc<App>,
        client: TwitchClient,
        journal: Arc<Mutex<ClaimJournal>>,
        intent: Receiver<Intent>,
        events: mpsc::Receiver<Event>,
    ) -> Self {
        let now = Instant::now();
        Self {
            app,
            client,
            journal,
            intent,
            seen: Intent::default(),
            events,
            campaigns: vec![],
            channels: vec![],
            streamers: vec![],
            refresh_streamers: HashMap::new(),
            streamer_reads: CancellationToken::new(),
            channels_loaded: false,
            mode: MiningMode::default(),
            channel_reads: CancellationToken::new(),
            status: InventoryStatus::default(),
            watching: None,
            watch_source: Source::Drops,
            watch_broadcast: None,
            progress_started: now,
            progress_updated: now,
            poll_cancel: CancellationToken::new(),
            paused: false,
            pause_revision: 0,
            watch_started: now,
            manual: None,
            lookup: None,
            manual_pending: None,
            manual_error: None,
            jobs: JoinSet::new(),
            busy: HashSet::new(),
            watch_abort: None,
            playback_cancel: None,
            playback: None,
            next_playback: now,
            watch_failures: 0,
            watch_progress: None,
            epoch: 0,
            refresh: true,
            channels_dirty: false,
            publish: false,
            next_refresh: now,
            next_streamer_check: now + STREAMER_CHECK_INTERVAL,
            next_watch: now,
            poll_at: None,
            last_progress: None,
            next_retry: now,
            refresh_channels: HashMap::new(),
            channel_events: HashMap::new(),
            broadcast_checks: HashMap::new(),
            beacon_events: HashMap::new(),
            viewer_events: HashMap::new(),
            notifications: HashSet::new(),
            claim_retry: HashMap::new(),
            claim_wait: None,
            last_inventory: now,
            next_progress_refresh: now,
            next_time_check: now,
            next_transition: None,
            pending_claims: vec![],
            rejected_account_ids: HashSet::new(),
            avoided: HashMap::new(),
            unclaimed_inventory: HashMap::new(),
        }
    }
    async fn run(&mut self, pool: &mut PubSub) -> Result<(), TwitchError> {
        self.apply_intent(pool).await;
        self.subscribe_channels(pool);
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = self.client.http.cancel.cancelled() => return Err(TwitchError::Cancelled),
                changed = self.intent.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    self.apply_intent(pool).await;
                }
                Some(event) = self.events.recv() => self.event(event).await?,
                Some(result) = self.jobs.join_next(), if !self.jobs.is_empty() => {
                    self.finish_job(result, pool).await?;
                }
                _ = tick.tick() => {}
            }
            if self.next_transition.is_some_and(|at| Utc::now() >= at) {
                self.channels_dirty = true;
                self.publish = true;
                self.set_transition();
            }
            let settings = self.app.settings.read().await.clone();
            // A settings write may finish before its command reaches the supervisor.
            self.sync_channel_source(&settings, pool);
            let previous = self.watching;
            self.reselect(&settings).await;
            if previous != self.watching
                && self.channels.len() + self.streamers.len()
                    > crate::twitch::channels::MAX_CHANNELS
            {
                self.subscribe_channels(pool);
            }
            self.publish_and_schedule(&settings).await?;
        }
    }

    async fn publish_and_schedule(&mut self, settings: &Settings) -> Result<(), TwitchError> {
        if self.publish {
            self.publish(settings).await?;
            self.publish = false;
        }
        // Archiving and discovery can both yield to a settings save. Leave the
        // next selection to the worker loop before starting any obsolete work.
        if *self.app.settings.read().await == *settings {
            if Instant::now() >= self.next_retry {
                self.schedule(settings).await;
            } else {
                self.schedule_during_backoff(settings);
            }
        }
        let app = self.app.clone();
        let current = app.settings.read().await;
        if *current == *settings {
            self.schedule_playback(settings);
        }
        Ok(())
    }

    async fn apply_intent(&mut self, pool: &PubSub) {
        let intent = self.intent.borrow_and_update().clone();
        if intent.clear != self.seen.clear {
            self.cancel_watch();
            self.playback = None;
            self.next_playback = Instant::now();
            self.app.snapshot.write().await.current_drop = None;
            self.epoch = self.epoch.wrapping_add(1);
            self.campaigns.clear();
            self.rejected_account_ids.clear();
            self.unclaimed_inventory.clear();
            self.channels.clear();
            self.streamers.clear();
            self.refresh_streamers.clear();
            self.channels_loaded = false;
            self.watching = None;
            self.watch_source = Source::Drops;
            self.watch_broadcast = None;
            self.watch_started = Instant::now();
            self.watch_progress = None;
            self.last_progress = None;
            self.watch_failures = 0;
            self.manual = None;
            self.avoided.clear();
            self.lookup = None;
            self.manual_pending = None;
            self.manual_error = None;
            self.poll_at = None;
            self.claim_wait = None;
            self.refresh_channels.clear();
            self.channel_events.clear();
            self.broadcast_checks.clear();
            self.beacon_events.clear();
            self.viewer_events.clear();
            self.status = InventoryStatus::default();
            pool.set_channels(&[]);
            self.publish = true;
        }
        if intent.refresh != self.seen.refresh {
            self.refresh |=
                intent.clear != self.seen.clear || !self.busy.contains(&JobKind::Inventory);
            self.next_retry = Instant::now();
        }
        let settings = self.app.settings.read().await.clone();
        self.sync_channel_source(&settings, pool);
        if intent.settings != self.seen.settings {
            self.channels_dirty = true;
            self.publish = true;
            let minutes = settings.minimum_refresh_interval_minutes;
            self.next_refresh = self.last_inventory + Duration::from_secs(u64::from(minutes) * 60);
        }
        self.apply_manual(&intent);
        // A channel ID may still be waiting for this generation's first directory result.
        self.seen.refresh = intent.refresh;
        self.seen.clear = intent.clear;
        self.seen.settings = intent.settings;
    }
}
