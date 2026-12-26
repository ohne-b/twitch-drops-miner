use super::*;

#[tokio::test]
async fn interrupted_final_claim_recovers_without_catalog_and_never_crosses_accounts() {
    let server = MockServer::start().await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("account-instance".into());
    let pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &Settings::default(),
    );
    miner.journal.lock().await.prepare(pending.clone()).unwrap();
    let mut other = pending.clone();
    other.user_id = 99;
    miner.journal.lock().await.prepare(other).unwrap();
    miner.campaigns.clear();
    miner.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    let too_old = HashMap::from([(
        pending.benefits[0].clone(),
        pending.starts_at - chrono::Duration::seconds(1),
    )]);
    miner.recover_claims(&too_old).await.unwrap();
    assert_eq!(miner.app.history.lock().await.total(), 0);
    assert_eq!(miner.pending_claims.len(), 1);
    assert_eq!(miner.pending_claims[0].instance, "account-instance");
    let evidence = HashMap::from([(
        pending.benefits[0].clone(),
        pending.starts_at + chrono::Duration::seconds(1),
    )]);
    // A failed archive write leaves the journal intact after the idempotent history write.
    let archive = dir.path().join("completed_campaigns.json");
    std::fs::create_dir(&archive).unwrap();
    assert_eq!(
        miner.recover_claims(&evidence).await,
        Err(TwitchError::Storage)
    );
    assert_eq!(ClaimJournal::load(dir.path()).unwrap().pending(42).len(), 1);
    std::fs::remove_dir(&archive).unwrap();
    miner.recover_claims(&evidence).await.unwrap();
    miner.recover_claims(&evidence).await.unwrap();
    assert_eq!(History::load(dir.path()).total(), 1);
    assert!(CampaignArchive::load(dir.path()).merge(vec![], Utc::now())[0].finished);
    let journal = ClaimJournal::load(dir.path()).unwrap();
    assert!(journal.pending(42).is_empty());
    assert_eq!(journal.pending(99).len(), 1);
    pool.close().await;
}

#[tokio::test]
async fn pending_claim_replays_its_account_instance_only_within_original_grace_period() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        assert_eq!(
            query["variables"]["input"]["dropInstanceID"],
            "account-instance"
        );
        json!({"data":{"claimDropRewards":{"status":"DROP_INSTANCE_ALREADY_CLAIMED"}}})
    })
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("account-instance".into());
    let pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &Settings::default(),
    );
    miner.journal.lock().await.prepare(pending.clone()).unwrap();
    miner.campaigns.clear();
    miner.recover_claims(&HashMap::new()).await.unwrap();
    miner.pending_claims[0].retry_until = Utc::now();
    miner.schedule(&Settings::default()).await;
    assert!(miner.jobs.is_empty());
    miner.pending_claims[0].retry_until = pending.retry_until;
    miner.schedule(&Settings::default()).await;
    finish_job(&mut miner, &pool).await;
    assert_eq!(History::load(dir.path()).total(), 1);
    assert!(CampaignArchive::load(dir.path()).merge(vec![], Utc::now())[0].finished);
    assert!(miner.pending_claims.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn pending_award_inference_cannot_override_explicit_unclaimed_account_state() {
    let server = MockServer::start().await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("account-instance".into());
    let pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &Settings::default(),
    );
    miner.journal.lock().await.prepare(pending.clone()).unwrap();
    assert!(!miner.campaigns[0].drops[0].claimed);
    assert!(miner.campaigns[0].drops[0].confirmed_at.is_some());
    let awards = HashMap::from([(
        pending.benefits[0].clone(),
        pending.starts_at + chrono::Duration::seconds(1),
    )]);
    miner.recover_claims(&awards).await.unwrap();
    let history_count = History::load(dir.path()).total();
    let journal_count = ClaimJournal::load(dir.path()).unwrap().pending(42).len();
    pool.close().await;
    assert_eq!(
        history_count, 0,
        "award inference must not override the explicit account isClaimed:false edge"
    );
    assert_eq!(journal_count, 1);
}

#[tokio::test]
async fn rejected_account_records_block_award_recovery_but_preserve_durable_receipts() {
    for mode in ["malformed", "duplicate"] {
        for retention in ["active", "upcoming", "expired", "cold_start"] {
            for receipt in [false, true] {
                let server = MockServer::start().await;
                let (dir, mut mining, _intent, mut pool) = miner(&server).await;
                mining.campaigns[0].drops[0].claim_id = Some("account-instance".into());
                let pending = PendingClaim::new(
                    42,
                    &mining.campaigns[0],
                    &mining.campaigns[0].drops[0],
                    &Settings::default(),
                );
                mining
                    .journal
                    .lock()
                    .await
                    .prepare(pending.clone())
                    .unwrap();
                if receipt {
                    mining
                        .journal
                        .lock()
                        .await
                        .confirm(42, &pending.entry.id)
                        .unwrap();
                }
                // Reload the journal as on restart, including its confirmed receipt.
                mining.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
                match retention {
                    "cold_start" => mining.campaigns.clear(),
                    "upcoming" => {
                        mining.campaigns[0].starts_at = Utc::now() + chrono::Duration::hours(1)
                    }
                    "expired" => {
                        mining.campaigns[0].ends_at = Utc::now() - chrono::Duration::seconds(1);
                        mining.campaigns[0].drops[0].confirm(60, Utc::now());
                    }
                    _ => {}
                }
                let unclaimed = campaign_json("one");
                let mut rejected = unclaimed.clone();
                let records = if mode == "malformed" {
                    rejected["allow"]
                        .as_object_mut()
                        .unwrap()
                        .remove("channels");
                    vec![rejected]
                } else {
                    rejected["timeBasedDrops"][0]["self"]["isClaimed"] = json!(true);
                    vec![unclaimed, rejected]
                };
                let awarded_at = pending.starts_at + chrono::Duration::seconds(1);
                let benefit = pending.benefits[0].clone();
                gql_mock(&server, move |_| {
                    json!({"data":{"currentUser":{"inventory":{
                        "dropCampaignsInProgress":records,
                        "gameEventDrops":[{"id":benefit,"lastAwardedAt":awarded_at.to_rfc3339()}]
                    }}}})
                })
                .await;
                // A matching public record must not substitute its award assumptions.
                Mock::given(method("GET")).and(path("/catalog"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                        "refreshedAt":Utc::now().to_rfc3339(),"games":[{"gameId":"1","rewards":[campaign_json("one")]}]
                    }))).mount(&server).await;
                let requested_at = Utc::now();
                let inventory = mining.client.inventory().await.unwrap();
                mining
                    .complete(
                        Job::Inventory {
                            result: Ok(inventory),
                            requested_at,
                            refresh_sequence: 0,
                        },
                        &pool,
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    History::load(dir.path()).total(),
                    usize::from(receipt),
                    "{mode}/{retention}/{receipt}"
                );
                assert_eq!(
                    ClaimJournal::load(dir.path()).unwrap().pending(42).len(),
                    usize::from(!receipt)
                );
                if retention != "cold_start" {
                    assert_eq!(mining.campaigns.len(), 1);
                    assert_eq!(mining.campaigns[0].drops[0].claimed, receipt);
                } else {
                    assert!(mining.campaigns.is_empty());
                }
                // Without a receipt, recovery must leave the exact issued instance pending.
                if !receipt {
                    assert_eq!(mining.pending_claims[0].instance, "account-instance");
                }
                pool.close().await;
            }
        }
    }
}

#[tokio::test]
async fn preclaim_publication_and_shutdown_leave_a_durable_receipt_for_finished_recovery() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("account-instance".into());
    let settings = Settings::default();
    let pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &settings,
    );
    let history_revision = miner.app.snapshot.read().await.history_revision;
    // The durable RPC result must invalidate History even without a catalog record.
    miner.campaigns.clear();
    assert_eq!(
        claim(&miner.app, &miner.client, &miner.journal, pending)
            .await
            .unwrap(),
        ClaimOutcome::Claimed
    );
    assert!(ClaimJournal::load(dir.path()).unwrap().pending(42)[0].confirmed);
    assert_eq!(
        miner.app.snapshot.read().await.history_revision,
        history_revision + 1
    );
    miner
        .event(Event::Viewers { id: 10, count: 500 })
        .await
        .unwrap();
    miner.publish(&settings).await.unwrap();
    miner.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    miner.campaigns.clear();
    miner.recover_claims(&HashMap::new()).await.unwrap();
    assert_eq!(
        miner.app.snapshot.read().await.history_revision,
        history_revision + 1
    );
    assert_eq!(History::load(dir.path()).total(), 1);
    assert_eq!(
        CampaignArchive::load(dir.path())
            .merge(vec![], Utc::now())
            .len(),
        1
    );
    assert!(
        ClaimJournal::load(dir.path())
            .unwrap()
            .pending(42)
            .is_empty()
    );
    pool.close().await;
}

#[tokio::test]
async fn acknowledged_claim_survives_contradictory_inventory_restart_and_history_clear() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings::default();
    let mut notifications = miner.app.notifications.subscribe();
    miner.campaigns[0].linked = Some(false);
    miner.campaigns[0].drops[0].claim_id = Some("instance".into());
    let original = miner.campaigns[0].clone();
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert!(notifications.try_recv().is_ok());
    for iteration in 0..4 {
        if iteration == 2 {
            miner.app.history.lock().await.clear().unwrap();
            let (_sender, receiver) = watch::channel(Intent::default());
            let (_sender, events) = mpsc::channel(256);
            miner = Mining::new(
                miner.app.clone(),
                miner.client.clone(),
                Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap())),
                receiver,
                events,
            );
        }
        let requested_at = Utc::now();
        let mut fresh = original.clone();
        fresh.drops[0].confirmed_at = Some(requested_at);
        miner
            .complete(
                Job::Inventory {
                    requested_at,
                    refresh_sequence: 0,
                    result: Ok(Inventory {
                        campaigns: vec![fresh],
                        status: InventoryStatus {
                            available: true,
                            ..Default::default()
                        },
                        awards: HashMap::new(),
                        rejected_account_ids: HashSet::new(),
                    }),
                },
                &pool,
            )
            .await
            .unwrap();
        assert!(
            !miner.campaigns[0].drops[0].claimed,
            "fresh inventory remains authoritative"
        );
        miner.schedule(&settings).await;
        assert!(!miner.busy.contains(&JobKind::Claim));
        assert!(notifications.try_recv().is_err());
    }
    assert_eq!(History::load(dir.path()).total(), 0);
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .is_some_and(|v| v["operationName"] == "DropsPage_ClaimDropRewards"))
            .count(),
        1
    );
    assert!(ClaimJournal::load(dir.path()).unwrap().acknowledged(
        42,
        &original.drops[0],
        Some(false)
    ));
    pool.close().await;
}

#[tokio::test]
async fn claim_receipts_allow_linking_and_new_instances_without_repeat_announcements() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings::default();
    let mut notifications = miner.app.notifications.subscribe();
    for (index, (instance, linked)) in [("first", false), ("first", true), ("second", true)]
        .into_iter()
        .enumerate()
    {
        miner.campaigns[0].linked = Some(linked);
        miner.campaigns[0].drops[0].claim_id = Some(instance.into());
        miner.campaigns[0].drops[0].claimed = false;
        miner.schedule(&settings).await;
        finish_job(&mut miner, &pool).await;
        assert_eq!(notifications.try_recv().is_ok(), index == 0);
        miner.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    }
    let mut old = miner.campaigns[0].drops[0].clone();
    old.claim_id = Some("first".into());
    let journal = miner.journal.lock().await;
    assert!(journal.acknowledged(42, &old, Some(false)));
    assert!(journal.acknowledged(42, &old, Some(true)));
    assert!(!journal.acknowledged(99, &old, Some(true)));
    drop(journal);
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .is_some_and(|v| v["operationName"] == "DropsPage_ClaimDropRewards"))
            .count(),
        3
    );
    pool.close().await;
}

#[tokio::test]
async fn claim_receipts_prune_only_after_durable_recovery_and_read_legacy_records() {
    let server = MockServer::start().await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("instance".into());
    let mut pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &Settings::default(),
    );
    pending.confirmed = true;
    pending.retry_until = Utc::now();
    let mut legacy = serde_json::to_value(&pending).unwrap();
    legacy.as_object_mut().unwrap().remove("settled");
    legacy.as_object_mut().unwrap().remove("linked");
    std::fs::write(
        dir.path().join("pending_claims.json"),
        serde_json::to_vec(&vec![legacy]).unwrap(),
    )
    .unwrap();
    miner.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    miner.journal.lock().await.prune(Utc::now()).unwrap();
    assert_eq!(miner.journal.lock().await.pending(42).len(), 1);
    let history_path = dir.path().join("drop_history.json");
    std::fs::create_dir(&history_path).unwrap();
    assert_eq!(
        miner.recover_claims(&HashMap::new()).await,
        Err(TwitchError::Storage)
    );
    assert_eq!(ClaimJournal::load(dir.path()).unwrap().pending(42).len(), 1);
    std::fs::remove_dir(history_path).unwrap();
    miner.recover_claims(&HashMap::new()).await.unwrap();
    assert_eq!(History::load(dir.path()).total(), 1);
    assert!(
        !ClaimJournal::load(dir.path())
            .unwrap()
            .settled(42, &pending.entry.id)
    );
    assert!(miner.journal.lock().await.pending(42).is_empty());
    pool.close().await;
}

#[tokio::test]
async fn inventory_recovery_before_claim_completion_preserves_evidence_and_first_notification() {
    for fresh_request in [false, true] {
        let server = MockServer::start().await;
        gql_mock(
            &server,
            |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
        )
        .await;
        let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
        let mut notifications = miner.app.notifications.subscribe();
        miner.campaigns[0].drops[0].claim_id = Some("instance".into());
        miner.schedule(&Settings::default()).await;
        let completed = miner.jobs.join_next().await.unwrap();
        let fresh_at = Utc::now();
        let mut fresh = miner.campaigns[0].clone();
        fresh.drops[0].confirmed_at = Some(fresh_at);
        miner
            .complete(
                Job::Inventory {
                    requested_at: if fresh_request {
                        fresh_at
                    } else {
                        fresh_at - chrono::Duration::hours(1)
                    },
                    refresh_sequence: 0,
                    result: Ok(Inventory {
                        campaigns: vec![fresh],
                        status: InventoryStatus {
                            available: true,
                            ..Default::default()
                        },
                        awards: HashMap::new(),
                        rejected_account_ids: HashSet::new(),
                    }),
                },
                &pool,
            )
            .await
            .unwrap();
        assert_eq!(miner.campaigns[0].drops[0].claimed, !fresh_request);
        miner.finish_job(completed, &pool).await.unwrap();
        assert_eq!(miner.campaigns[0].drops[0].claimed, !fresh_request);
        if fresh_request {
            assert_eq!(miner.campaigns[0].drops[0].confirmed_at, Some(fresh_at));
        }
        assert!(notifications.try_recv().is_ok());
        miner.schedule(&Settings::default()).await;
        assert!(!miner.busy.contains(&JobKind::Claim));
        assert!(notifications.try_recv().is_err());
        pool.close().await;
    }
}

#[tokio::test]
async fn cache_clear_fences_queued_discovery_but_settles_a_completed_claim() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, mut miner, intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("instance".into());
    miner.schedule(&Settings::default()).await;
    let claim = miner.jobs.join_next().await.unwrap();
    let channels = miner.channels.clone();
    miner.spawn(JobKind::Channels, async move {
        Job::Channels {
            result: Ok(channels),
            requested_at: Instant::now(),
        }
    });
    let discovery = miner.jobs.join_next().await.unwrap();
    assert_eq!(miner.journal.lock().await.pending(42).len(), 1);
    miner.app.history.lock().await.clear().unwrap();
    intent.send_modify(|intent| {
        intent.clear += 1;
        intent.refresh += 1;
    });
    miner.apply_intent(&pool).await;
    miner.finish_job(discovery, &pool).await.unwrap();
    miner.finish_job(claim, &pool).await.unwrap();
    assert!(miner.busy.is_empty());
    assert!(miner.channels.is_empty());
    assert!(!miner.channels_loaded);
    assert!(miner.journal.lock().await.pending(42).is_empty());
    assert_eq!(History::load(dir.path()).total(), 0);
    pool.close().await;
}
