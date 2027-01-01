use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClaimOutcome {
    Claimed,
    NotClaimed,
    Disabled,
}

impl Mining {
    pub(super) async fn schedule_claim(
        &mut self,
        settings: &Settings,
        now: Instant,
        wall: chrono::DateTime<Utc>,
    ) -> bool {
        let user_id = self.client.user_id;
        let due = |id: &str| self.claim_retry.get(id).is_none_or(|at| now >= *at);
        let receipts = self.journal.lock().await;
        let candidate = self
            .campaigns
            .iter()
            .filter(|c| !c.upcoming(wall))
            .flat_map(|c| c.drops.iter().map(move |d| (c, d)))
            .find(|(c, d)| {
                d.can_claim(c.ends_at, wall)
                    && !receipts.acknowledged(user_id, d, c.linked)
                    && due(&d.id)
            })
            .map(|(c, d)| PendingClaim::new(user_id, c, d, settings))
            .or_else(|| {
                self.pending_claims
                    .iter()
                    .find(|p| wall < p.retry_until && due(&p.entry.id))
                    .cloned()
            });
        let Some(pending) = candidate else {
            return false;
        };
        let id = pending.entry.id.clone();
        let announce = !receipts.settled(user_id, &id);
        drop(receipts);

        let attempted_at = pending.entry.claimed_at;
        let client = self.client.clone();
        let app = self.app.clone();
        let journal = self.journal.clone();
        self.spawn(JobKind::Claim, async move {
            let result = claim(&app, &client, &journal, pending).await;
            Job::Claim {
                id,
                announce,
                attempted_at,
                result,
            }
        });
        true
    }

    pub(super) async fn complete_claim(
        &mut self,
        id: String,
        attempted_at: chrono::DateTime<Utc>,
        announce: bool,
        now: Instant,
    ) -> Result<(), TwitchError> {
        use crate::app::activity::{ActivityEvent, Category, Severity};

        self.recover_claims(&HashMap::new()).await?;
        let truncated = self.discovery_may_be_truncated();
        for campaign in &mut self.campaigns {
            let Some(index) = campaign.drops.iter().position(|drop| drop.id == id) else {
                continue;
            };
            if self
                .unclaimed_inventory
                .get(&id)
                .is_none_or(|at| *at <= attempted_at)
            {
                campaign.drops[index].mark_claimed(attempted_at);
            }
            let drop = &campaign.drops[index];
            // A claim can arrive before final progress or unlock a new branch.
            if drop.claimed
                && (truncated
                    || campaign
                        .drops
                        .iter()
                        .any(|d| !d.claimed && d.prerequisites.contains(&id)))
            {
                self.channels_dirty = true;
            }
            if announce {
                let mut event = ActivityEvent::new(
                    "status.claimed_drop",
                    Category::Claims,
                    Severity::Info,
                    &[("drop", &drop.name)],
                );
                event.drop_id = Some(drop.id.clone());
                event.campaign_id = Some(campaign.id.clone());
                self.app.record_activity(event).await;
                self.app.notify_claimed(self.client.user_id, campaign, drop);
            }
            break;
        }
        self.claim_retry.remove(&id);
        self.claim_wait = Some((id, now + Duration::from_secs(4), 0));
        self.publish = true;
        Ok(())
    }

    pub(super) async fn recover_claims(
        &mut self,
        awards: &HashMap<String, chrono::DateTime<Utc>>,
    ) -> Result<(), TwitchError> {
        let unclaimed: HashSet<_> = self
            .campaigns
            .iter()
            .flat_map(|c| &c.drops)
            .filter(|d| !d.claimed && d.confirmed_at.is_some())
            .map(|d| d.id.clone())
            .collect();
        let confirmed: HashSet<_> = self
            .campaigns
            .iter()
            .flat_map(|c| &c.drops)
            .filter(|d| d.claimed)
            .map(|d| d.id.clone())
            .collect();
        let app = self.app.clone();
        let journal = self.journal.clone();
        let user_id = self.client.user_id;
        let awards = awards.clone();
        let rejected_account_ids = self.rejected_account_ids.clone();
        let (pending, recovered) = tokio::task::spawn_blocking(move || {
            let mut journal = journal.blocking_lock();
            let mut recovered = HashMap::new();
            for pending in journal.pending(user_id).into_iter().filter(|p| {
                p.confirmed
                    || confirmed.contains(&p.entry.id)
                    || (!rejected_account_ids.contains(&p.entry.campaign_id)
                        && !unclaimed.contains(&p.entry.id)
                        && p.confirmed_by(&awards))
            }) {
                record_claim(&app, &pending)?;
                journal.settle(user_id, &pending.entry.id)?;
                recovered.insert(pending.entry.id.clone(), pending.entry.claimed_at);
            }
            journal.prune(Utc::now())?;
            Ok::<_, anyhow::Error>((journal.pending(user_id), recovered))
        })
        .await
        .map_err(|_| TwitchError::Storage)?
        .map_err(|_| TwitchError::Storage)?;
        self.pending_claims = pending;
        for drop in self.campaigns.iter_mut().flat_map(|c| &mut c.drops) {
            if let Some(at) = recovered.get(&drop.id)
                && self
                    .unclaimed_inventory
                    .get(&drop.id)
                    .is_none_or(|confirmed| *confirmed <= *at)
            {
                drop.mark_claimed(*at);
            }
        }
        Ok(())
    }
}

pub(super) async fn claim(
    app: &Arc<App>,
    client: &TwitchClient,
    journal: &Arc<Mutex<ClaimJournal>>,
    pending_claim: PendingClaim,
) -> Result<ClaimOutcome, TwitchError> {
    if pending_claim.user_id != client.user_id {
        return Err(TwitchError::Unauthorized);
    }
    let pending = journal.clone();
    let user_id = client.user_id;
    let pending_claim =
        tokio::task::spawn_blocking(move || pending.blocking_lock().prepare(pending_claim))
            .await
            .map_err(|_| TwitchError::Storage)?
            .map_err(|_| TwitchError::Storage)?;
    if pending_claim.settled {
        return Ok(ClaimOutcome::NotClaimed);
    }
    // A settings save can overtake a queued job or its durable intent write.
    if !pending_claim.confirmed && !app.settings.read().await.auto_claim_drops {
        return Ok(ClaimOutcome::Disabled);
    }
    let claimed = pending_claim.confirmed || client.claim(&pending_claim.instance).await?;
    let app = app.clone();
    let journal = journal.clone();
    tokio::task::spawn_blocking(move || {
        if claimed {
            // Keep the receipt until the owner applies the result or reconciles
            // it after restart. A preclaim publication cannot destroy its evidence.
            journal
                .blocking_lock()
                .confirm(user_id, &pending_claim.entry.id)?;
            app.import_history(vec![pending_claim.entry.clone()])?;
        } else {
            journal
                .blocking_lock()
                .finish(user_id, &pending_claim.entry.id)?;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .map_err(|_| TwitchError::Storage)?
    .map_err(|_| TwitchError::Storage)?;
    Ok(if claimed {
        ClaimOutcome::Claimed
    } else {
        ClaimOutcome::NotClaimed
    })
}

pub(super) fn record_claim(app: &App, claim: &PendingClaim) -> anyhow::Result<()> {
    app.import_history(vec![claim.entry.clone()])?;
    if let Some(completed) = &claim.completed_campaign {
        app.archive
            .blocking_lock()
            .update(&[completed.clone().into()])?;
    }
    Ok(())
}
