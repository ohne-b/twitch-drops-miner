use super::*;
use chrono::DateTime;

impl Mining {
    pub(super) async fn apply_inventory(
        &mut self,
        mut inventory: Inventory,
        requested_at: DateTime<Utc>,
        refresh_sequence: u64,
        settings: &Settings,
        now: Instant,
    ) -> Result<(), TwitchError> {
        self.reconcile_campaigns(
            &mut inventory.campaigns,
            inventory.status.available,
            requested_at,
        );
        self.campaigns = inventory.campaigns;
        self.status = inventory.status;
        self.rejected_account_ids = inventory.rejected_account_ids;
        self.recover_claims(&inventory.awards).await?;
        let observed_at = Utc::now();
        let entries = self
            .campaigns
            .iter()
            .flat_map(|campaign| {
                campaign
                    .drops
                    .iter()
                    .filter(|drop| drop.claimed)
                    .map(move |drop| {
                        let mut entry =
                            campaign.history_entry(drop, drop.claimed_at.unwrap_or(observed_at));
                        entry.claimed_at_is_observed = drop.claimed_at.is_none();
                        entry
                    })
            })
            .collect();
        let app = self.app.clone();
        tokio::task::spawn_blocking(move || app.import_history(entries))
            .await
            .map_err(|_| TwitchError::Storage)?
            .map_err(|_| TwitchError::Storage)?;
        self.last_inventory = now;
        self.set_transition();
        self.next_refresh =
            now + Duration::from_secs(u64::from(settings.minimum_refresh_interval_minutes) * 60);
        self.channels_dirty = true;
        self.publish_snapshot(settings, Some(refresh_sequence))
            .await?;
        self.publish = false;
        Ok(())
    }

    fn reconcile_campaigns(
        &mut self,
        campaigns: &mut Vec<Campaign>,
        complete: bool,
        requested_at: DateTime<Utc>,
    ) {
        // A drop ID alone does not establish that progress belongs to this campaign.
        let previous: HashMap<_, _> = self
            .campaigns
            .iter()
            .flat_map(|campaign| {
                campaign
                    .drops
                    .iter()
                    .map(move |drop| ((&campaign.id, &drop.id), drop))
            })
            .collect();
        for campaign in campaigns.iter_mut() {
            for drop in &mut campaign.drops {
                // Capture fresh account evidence before merging any earlier live reports.
                drop.inventory_at = drop.confirmed_at.map(|_| requested_at);
                if drop.inventory_at.is_some() {
                    if !drop.claimed {
                        self.unclaimed_inventory
                            .entry(drop.id.clone())
                            .and_modify(|at| *at = (*at).max(requested_at))
                            .or_insert(requested_at);
                    } else if self
                        .unclaimed_inventory
                        .get(&drop.id)
                        .is_some_and(|at| *at <= requested_at)
                    {
                        self.unclaimed_inventory.remove(&drop.id);
                    }
                }
                if let Some(old) = previous.get(&(&campaign.id, &drop.id)) {
                    drop.reconcile_inventory(old, requested_at);
                }
            }
        }

        if !complete {
            // Append missing campaigns in their existing order, without refreshing evidence.
            let now = Utc::now();
            let received: HashSet<_> = campaigns.iter().map(|c| &c.id).collect();
            let retained: Vec<_> = self
                .campaigns
                .drain(..)
                .filter(|c| {
                    !received.contains(&c.id)
                        && (c.active(now) || c.upcoming(now) || c.needs_progress_refresh(now))
                })
                .collect();
            campaigns.extend(retained);
        }
        let mut present = HashSet::new();
        for drop in campaigns.iter_mut().flat_map(|c| &mut c.drops) {
            // Release stale estimate ceilings on both refreshed and retained records.
            if drop.estimated_minutes >= MAX_ESTIMATED_MINUTES
                && drop.confirmed_at.is_none_or(|at| at <= requested_at)
            {
                drop.estimated_minutes = 0;
            }
            present.insert(&drop.id);
        }
        self.unclaimed_inventory
            .retain(|id, _| present.contains(id));
    }

    pub(super) fn set_transition(&mut self) {
        let now = Utc::now();
        self.next_transition = self
            .campaigns
            .iter()
            .flat_map(|c| {
                [c.starts_at, c.ends_at]
                    .into_iter()
                    .chain(c.drops.iter().flat_map(|d| [d.starts_at, d.ends_at]))
            })
            .flat_map(|at| [at - chrono::Duration::hours(1), at])
            .filter(|at| *at > now)
            .min();
    }

    pub(super) fn preserve_channel_events(
        &mut self,
        channels: &mut [Channel],
        requested_at: Instant,
    ) {
        for channel in channels {
            if channel.online()
                && self
                    .viewer_events
                    .get(&channel.identity.id)
                    .is_some_and(|at| *at > requested_at)
                && let Some(current) = self
                    .channels
                    .iter()
                    .find(|c| c.identity.id == channel.identity.id)
            {
                channel.viewers = current.viewers;
            }
            if self
                .channel_events
                .get(&channel.identity.id)
                .is_some_and(|at| *at > requested_at)
                && let Some(current) = self
                    .channels
                    .iter()
                    .find(|c| c.identity.id == channel.identity.id)
            {
                *channel = current.clone();
            }
            // Stream metadata never discovers beacon addresses. For the same
            // broadcast, the owner has the latest acknowledgement/invalidation.
            if let Some(current) = self.channels.iter().find(|c| {
                c.identity.id == channel.identity.id && c.broadcast_id == channel.broadcast_id
            }) {
                channel.beacon_url = current.beacon_url.clone();
            }
            if self.watching == Some(channel.identity.id)
                && self.channels.iter().any(|c| {
                    c.identity.id == channel.identity.id && c.broadcast_id != channel.broadcast_id
                })
            {
                // A new broadcast on the same channel also starts a new watch context.
                self.watch_started = Instant::now();
                self.watch_progress = None;
                self.last_progress = None;
                self.poll_at = None;
            }
        }
    }
}
