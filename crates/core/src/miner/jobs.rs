use super::*;
use crate::app::activity::{ActivityEvent, Category, Severity};
use tokio::task::JoinError;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum JobKind {
    Manual,
    Inventory,
    Channels,
    Watch,
    Playback,
    Poll,
    Claim,
    Update,
    Streamers,
    Notification,
}

pub(super) enum Job {
    Manual {
        revision: u64,
        requested_at: Instant,
        result: Box<Result<Option<Channel>, TwitchError>>,
    },
    Inventory {
        result: Result<Inventory, TwitchError>,
        requested_at: chrono::DateTime<Utc>,
        refresh_sequence: u64,
    },
    Channels {
        result: Result<Vec<Channel>, TwitchError>,
        requested_at: Instant,
    },
    Watch {
        channel: Box<Channel>,
        result: Result<bool, TwitchError>,
        requested_at: Instant,
        at: Instant,
    },
    Playback {
        state: Box<Playback>,
        requested_at: Instant,
        cancel: CancellationToken,
        result: Result<(), TwitchError>,
    },
    Poll {
        channel: u64,
        requested_at: Instant,
        result: Result<Option<(String, u32)>, TwitchError>,
    },
    Claim {
        id: String,
        announce: bool,
        attempted_at: chrono::DateTime<Utc>,
        result: Result<ClaimOutcome, TwitchError>,
    },
    Streamers {
        ids: Vec<u64>,
        result: Result<Vec<Channel>, TwitchError>,
        requested_at: Instant,
    },
    Update {
        result: Result<Vec<Channel>, TwitchError>,
        requested_at: Instant,
    },
    Notification(Result<(), TwitchError>),
}

pub(super) struct CompletedJob {
    epoch: u64,
    channel_reads: Option<CancellationToken>,
    kind: JobKind,
    job: Option<Job>,
}

impl Job {
    fn activity(&self) -> ActivityEvent {
        let (operation, category) = match self {
            Self::Manual { .. } => ("manual", Category::Mining),
            Self::Inventory { .. } => ("inventory", Category::Inventory),
            Self::Channels { .. } => ("channels", Category::Mining),
            Self::Watch { .. } => ("watch", Category::Mining),
            Self::Playback { .. } => ("playback", Category::Mining),
            Self::Poll { .. } => ("progress", Category::Mining),
            Self::Claim { .. } => ("claim", Category::Claims),
            Self::Update { .. } => ("streams", Category::Mining),
            Self::Streamers { .. } => ("streamers", Category::Mining),
            Self::Notification(_) => ("notification", Category::Account),
        };
        let mut event = ActivityEvent::new(
            "gui.backend.twitch_error",
            category,
            Severity::Warning,
            &[("operation", operation)],
        );
        match self {
            Self::Watch { channel, .. } => event.channel_id = Some(channel.identity.id),
            Self::Playback { state, .. } => event.channel_id = Some(state.channel),
            Self::Poll { channel, .. } => event.channel_id = Some(*channel),
            Self::Claim { id, .. } => event.drop_id = Some(id.clone()),
            _ => {}
        }
        event
    }
}

impl Mining {
    pub(super) fn spawn(
        &mut self,
        kind: JobKind,
        future: impl Future<Output = Job> + Send + 'static,
    ) {
        let epoch = self.epoch;
        let channel_reads = match kind {
            JobKind::Manual | JobKind::Channels | JobKind::Update => {
                Some(self.channel_reads.clone())
            }
            JobKind::Poll => Some(self.poll_cancel.clone()),
            JobKind::Streamers => Some(self.streamer_reads.clone()),
            _ => None,
        };
        self.busy.insert(kind);
        let abort = self.jobs.spawn(async move {
            let job = match &channel_reads {
                Some(cancel) => cancel.run_until_cancelled(future).await,
                None => Some(future.await),
            };
            CompletedJob {
                epoch,
                channel_reads,
                kind,
                job,
            }
        });
        if kind == JobKind::Watch {
            self.watch_abort = Some(abort);
        }
    }

    pub(super) async fn finish_job(
        &mut self,
        result: Result<CompletedJob, JoinError>,
        pool: &PubSub,
    ) -> Result<(), TwitchError> {
        let completed = match result {
            Ok(completed) => completed,
            // Only beacons are aborted directly. Playback returns its cancellation token.
            Err(error) if error.is_cancelled() => {
                self.busy.remove(&JobKind::Watch);
                self.watch_abort = None;
                return Ok(());
            }
            Err(_) => return Err(TwitchError::InvalidResponse),
        };
        self.busy.remove(&completed.kind);
        match completed.kind {
            JobKind::Watch => self.watch_abort = None,
            JobKind::Playback => self.playback_cancel = None,
            _ => {}
        }
        // A cancelled read can already be in the completion queue. Release
        // its slot above, but never let it overwrite the new mode or priorities.
        let Some(job) = completed.job else {
            return Ok(());
        };
        if completed
            .channel_reads
            .is_some_and(|cancel| cancel.is_cancelled())
        {
            // A completed session failure still applies after retiring a poll.
            if let Job::Poll {
                result: Err(error @ (TwitchError::Unauthorized | TwitchError::Cancelled)),
                ..
            } = job
            {
                return Err(error);
            }
            return Ok(());
        }
        // A cache clear fences old reads, but never discards a durable claim receipt.
        if completed.epoch == self.epoch || matches!(job, Job::Claim { .. }) {
            self.complete(job, pool).await?;
        }
        Ok(())
    }

    pub(super) async fn complete(&mut self, job: Job, pool: &PubSub) -> Result<(), TwitchError> {
        let settings = self.app.settings.read().await.clone();
        let now = Instant::now();
        let mut activity = job.activity();
        let shared_retry = !matches!(
            job,
            Job::Inventory { .. }
                | Job::Playback { .. }
                | Job::Notification(_)
                | Job::Streamers { .. }
        );

        // Ignored or inconclusive results return early. Only a successful operation
        // recovers earlier failures for the same channel or drop.
        let result = match job {
            Job::Manual {
                revision,
                requested_at,
                result,
            } => {
                let succeeded = result.is_ok();
                self.complete_lookup(revision, requested_at, *result, pool)?;
                if !succeeded {
                    return Ok(());
                }
                Ok(())
            }
            Job::Inventory {
                result: Ok(inventory),
                requested_at,
                refresh_sequence,
            } => {
                let complete = inventory.status.available;
                self.apply_inventory(inventory, requested_at, refresh_sequence, &settings, now)
                    .await?;
                if !complete {
                    return Ok(());
                }
                Ok(())
            }
            Job::Inventory {
                result: Err(error),
                refresh_sequence,
                ..
            } => {
                self.app
                    .finish_inventory_refresh(
                        refresh_sequence,
                        Some(message("gui.redesign.refresh_failed_detail", &[])),
                    )
                    .await;
                self.refresh = false;
                self.next_refresh = now + Duration::from_secs(60);
                self.next_progress_refresh = self.next_refresh;
                Err(error)
            }
            Job::Channels {
                result: Ok(channels),
                requested_at,
            } => {
                self.replace_channels(channels, requested_at, pool);
                if self.watching.is_none() {
                    self.idle_status(&settings).await;
                }
                Ok(())
            }
            Job::Channels {
                result: Err(error), ..
            } => {
                self.channels_dirty = true;
                Err(error)
            }
            Job::Streamers {
                ids,
                result,
                requested_at,
            } => {
                let outcome = result.and_then(|channels| {
                    let complete = channels.len() == ids.len();
                    self.update_channels(channels, requested_at, Source::Streamers, &settings);
                    complete.then_some(()).ok_or(TwitchError::InvalidResponse)
                });
                // Do not block unrelated watches, claims, or later batches while
                // retrying a failed stream lookup. Preserve newer PubSub events.
                for id in ids {
                    if let Some(due) = self.refresh_streamers.get_mut(&id)
                        && *due <= requested_at
                    {
                        *due = now + Duration::from_secs(10);
                    }
                }
                // Batches share one Activity entry. A healthy batch alone cannot
                // confirm recovery while earlier lookups still await a retry.
                if outcome.is_ok() && !self.refresh_streamers.is_empty() {
                    return Ok(());
                }
                outcome
            }
            Job::Update {
                result,
                requested_at,
            } => result.map(|channels| {
                self.update_channels(channels, requested_at, Source::Drops, &settings)
            }),
            Job::Playback {
                state,
                requested_at,
                cancel,
                result,
            } => {
                if cancel.is_cancelled() {
                    // Keep acknowledged segments across pause, never revive a cancelled URL.
                    if let Some(current) = &mut self.playback {
                        current.retain_checks(&state);
                    }
                    return Ok(());
                }
                if result == Err(TwitchError::Unauthorized) {
                    return Err(TwitchError::Unauthorized);
                }
                if requested_at < self.watch_started
                    || self.watch_paused(&settings)
                    || self.watching != Some(state.channel)
                    || self.watched_channel().is_none_or(|c| !state.matches(c))
                {
                    return Ok(());
                }
                self.playback = Some(*state);
                result
            }
            Job::Watch {
                channel,
                result,
                requested_at,
                at,
            } => {
                if let Err(error @ (TwitchError::Unauthorized | TwitchError::Cancelled)) = result {
                    return Err(error);
                }
                let id = channel.identity.id;
                if self.watch_paused(&settings) || !self.accept_beacon(*channel, requested_at, at) {
                    return Ok(());
                }
                if result == Ok(true) {
                    self.watch_failures = 0;
                    self.next_watch = at + WATCH_INTERVAL;
                    if self.watch_source == Source::Drops
                        && !settings.watchtime()
                        && requested_at >= self.progress_started
                    {
                        self.poll_at = Some(at + PROGRESS_DELAY);
                        self.check_watch_progress(id, &settings);
                    }
                    Ok(())
                } else {
                    let error = result.err().unwrap_or(TwitchError::Network);
                    if self.watch_failed(id, now) {
                        return Err(error);
                    }
                    Err(error)
                }
            }
            Job::Poll {
                channel,
                requested_at,
                result,
            } => {
                if let Err(error @ (TwitchError::Unauthorized | TwitchError::Cancelled)) = result {
                    return Err(error);
                }
                if !self.apply_poll(
                    channel,
                    requested_at,
                    result.as_ref().ok().and_then(Option::as_ref),
                    &settings,
                    now,
                ) {
                    return Ok(());
                }
                result.map(|_| ())
            }
            Job::Claim {
                id,
                result: Ok(ClaimOutcome::Claimed),
                announce,
                attempted_at,
            } => {
                self.complete_claim(id, attempted_at, announce, now).await?;
                Ok(())
            }
            Job::Claim {
                result: Ok(ClaimOutcome::Disabled),
                ..
            } => return Ok(()),
            Job::Claim { id, result, .. } => {
                self.claim_retry.insert(id, now + Duration::from_secs(60));
                let Err(error) = result else { return Ok(()) };
                Err(error)
            }
            Job::Notification(result) => result,
        };
        match result {
            Ok(()) => self.app.recover_activity(&activity).await,
            Err(error @ (TwitchError::Unauthorized | TwitchError::Cancelled)) => return Err(error),
            Err(error) => {
                if shared_retry {
                    self.next_retry = now + Duration::from_secs(10);
                }
                let description = error.to_string();
                activity.message = message("gui.backend.twitch_error", &[("error", &description)]);
                activity.args.insert("error".into(), description);
                self.app.record_activity(activity).await;
            }
        }
        Ok(())
    }
}
