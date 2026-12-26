use super::*;

#[tokio::test]
async fn already_claimed_automatic_badge_is_recorded_once_and_does_not_block_next_reward() {
    let server = MockServer::start().await;
    gql_mock(&server, |q| {
        assert_eq!(q["operationName"], "DropsPage_ClaimDropRewards");
        json!({"data":{"claimDropRewards":{"status":"DROP_INSTANCE_ALREADY_CLAIMED"}}})
    })
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings {
        auto_mine_badges: true,
        ..Settings::default()
    };
    *miner.app.settings.write().await = settings.clone();
    miner.campaigns[0].drops[0].benefits[0].kind = "BADGE".into();
    let mut next = miner.campaigns[0].drops[0].clone();
    next.id = "next-badge".into();
    next.prerequisites = vec!["drop-one".into()];
    miner.campaigns[0].drops.push(next);
    miner.campaigns[0].drops[0].claim_id = Some("earned-instance".into());
    miner.reselect(&settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert!(miner.campaigns[0].drops[0].claimed);
    assert_eq!(History::load(dir.path()).total(), 1);
    for _ in 0..8 {
        miner
            .complete(
                Job::Poll {
                    channel: 10,
                    requested_at: Instant::now(),
                    result: Ok(Some(("drop-one".into(), 60))),
                },
                &pool,
            )
            .await
            .unwrap();
    }
    assert!(
        miner.claim_wait.is_none(),
        "a stale CurrentDrop must not block watching forever"
    );
    assert_eq!(
        miner.campaigns[0]
            .first_drop(&settings, Utc::now())
            .unwrap()
            .id,
        "next-badge"
    );
    assert!(miner.journal.lock().await.pending(42).is_empty());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    assert!(!miner.busy.contains(&JobKind::Claim));
    miner.client.http.cancel.cancel();
    while miner.jobs.join_next().await.is_some() {}
    pool.close().await;
}

#[tokio::test]
async fn inventory_imports_confirmed_badges_without_claiming_or_resurrecting_cleared_history() {
    let server = MockServer::start().await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let mut notifications = miner.app.notifications.subscribe();
    let awarded_at = Utc::now() - chrono::Duration::minutes(1);
    let awards = HashMap::from([
        ("benefit-one".into(), awarded_at),
        ("benefit-unclaimed".into(), awarded_at),
    ]);
    let mut badge = campaign_json("one");
    badge["timeBasedDrops"][0]["self"] = serde_json::Value::Null;
    badge["timeBasedDrops"][0]["benefitEdges"][0]["benefit"]["distributionType"] = json!("BADGE");
    let mut unknown_time = campaign_json("unknown-time");
    unknown_time["timeBasedDrops"][0]["self"]["isClaimed"] = json!(true);
    let campaigns: Vec<_> = [badge, unknown_time, campaign_json("unclaimed")]
        .iter()
        .map(|v| Campaign::parse(v, &awards, Utc::now()).unwrap())
        .collect();
    miner.campaigns.push(
        Campaign::parse(&campaign_json("unknown-time"), &HashMap::new(), Utc::now()).unwrap(),
    );
    let started = Utc::now();
    for round in 0..3 {
        if round == 2 {
            miner.app.history.lock().await.clear().unwrap();
            *miner.app.history.lock().await = History::load(dir.path());
        }
        let (refresh_sequence, _) = miner.app.begin_inventory_refresh().await;
        let requested_at = Utc::now();
        if round == 0 {
            // Progress during refresh is not evidence that an incoming confirmed
            // claim (explicit account state or award inference) is unclaimed.
            for id in ["drop-one", "drop-unknown-time"] {
                miner
                    .event(Event::Progress {
                        id: id.into(),
                        minutes: 30,
                    })
                    .await
                    .unwrap();
            }
        }
        miner
            .complete(
                Job::Inventory {
                    result: Ok(Inventory {
                        rejected_account_ids: HashSet::new(),
                        campaigns: campaigns.clone(),
                        awards: awards.clone(),
                        status: InventoryStatus {
                            available: true,
                            checked_at: Some(Utc::now()),
                            catalog_updated_at: None,
                        },
                    }),
                    requested_at,
                    refresh_sequence,
                },
                &pool,
            )
            .await
            .unwrap();
        let history = History::load(dir.path());
        assert_eq!(history.total(), if round == 2 { 0 } else { 2 });
        if round == 0 {
            let entries = history.entries(&HistoryFilter::default());
            let badge = entries.iter().find(|e| e.id == "drop-one").unwrap();
            assert_eq!(badge.claimed_at, awarded_at);
            assert!(!badge.claimed_at_is_observed);
            let unknown = entries
                .iter()
                .find(|e| e.id == "drop-unknown-time")
                .unwrap();
            assert!(unknown.claimed_at_is_observed);
            assert!(unknown.claimed_at >= started);
            assert!(
                miner
                    .campaigns
                    .iter()
                    .find(|c| c.id == "one")
                    .unwrap()
                    .drops[0]
                    .claimed,
                "progress received during refresh must not erase Twitch claim evidence"
            );
        }
    }
    assert!(miner.jobs.is_empty());
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method != "POST"),
        "inventory imports must not make claim RPCs"
    );
    assert!(miner.journal.lock().await.pending(42).is_empty());
    assert!(notifications.try_recv().is_err());
    pool.close().await;
}

#[tokio::test]
async fn ignored_and_unselected_earned_rewards_are_claimed_once_and_archived_durably() {
    let server = MockServer::start().await;
    gql_mock(&server, |q| {
        assert_eq!(q["operationName"], "DropsPage_ClaimDropRewards");
        json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}})
    })
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let mut notifications = miner.app.notifications.subscribe();
    let settings = Settings {
        drop_name_blacklist: vec!["reward".into()],
        ..Settings::default()
    };
    miner.campaigns[0].drops[0].claim_id = Some("instance".into());
    miner.campaigns[0].ends_at = Utc::now() - chrono::Duration::hours(1);
    miner.schedule(&settings).await;
    miner.schedule(&settings).await;
    assert_eq!(miner.jobs.len(), 1);
    finish_job(&mut miner, &pool).await;
    let notification = notifications
        .try_recv()
        .expect("durable claim notification");
    let claim = notification.claim.expect("structured claim metadata");
    assert_eq!(claim.account, 42);
    assert_eq!(claim.drop_id, miner.campaigns[0].drops[0].id);
    assert!(miner.campaigns[0].drops[0].claimed);
    miner.publish(&settings).await.unwrap();
    assert!(miner.app.snapshot.read().await.wanted_items.is_empty());
    let history = History::load(dir.path());
    assert_eq!(history.total(), 1);
    assert_eq!(
        history.entries(&HistoryFilter::default())[0].image_url,
        "https://static-cdn.jtvnw.net/hat.png"
    );
    assert!(
        ClaimJournal::load(dir.path())
            .unwrap()
            .pending(42)
            .is_empty()
    );
    assert!(CampaignArchive::load(dir.path()).merge(vec![], Utc::now())[0].finished);
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
    assert!(notifications.try_recv().is_err());
    pool.close().await;
}

#[tokio::test]
async fn clearing_history_before_claim_receipt_reconciliation_does_not_restore_the_row() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].claim_id = Some("instance".into());
    let pending = PendingClaim::new(
        42,
        &miner.campaigns[0],
        &miner.campaigns[0].drops[0],
        &Settings::default(),
    );
    assert_eq!(
        claim(&miner.app, &miner.client, &miner.journal, pending)
            .await
            .unwrap(),
        ClaimOutcome::Claimed
    );
    assert_eq!(miner.app.history.lock().await.total(), 1);
    miner.app.history.lock().await.clear().unwrap();
    *miner.app.history.lock().await = History::load(dir.path());
    miner.recover_claims(&HashMap::new()).await.unwrap();
    assert_eq!(History::load(dir.path()).total(), 0);
    assert!(miner.journal.lock().await.pending(42).is_empty());
    assert!(miner.campaigns[0].drops[0].claimed);
    assert!(CampaignArchive::load(dir.path()).merge(vec![], Utc::now())[0].finished);
    pool.close().await;
}

#[tokio::test]
async fn claim_journal_recovers_after_history_write_failure_without_fabricating_claims() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
    )
    .await;
    let (dir, miner, _intent, mut pool) = miner(&server).await;
    let mut campaign = miner.campaigns[0].clone();
    campaign.drops[0].claim_id = Some("instance".into());
    let entry = PendingClaim::new(42, &campaign, &campaign.drops[0], &Settings::default());
    let file = dir.path().join("drop_history.json");
    std::fs::create_dir(&file).unwrap();
    assert_eq!(
        claim(&miner.app, &miner.client, &miner.journal, entry.clone()).await,
        Err(TwitchError::Storage)
    );
    assert_eq!(miner.app.history.lock().await.total(), 0);
    assert_eq!(ClaimJournal::load(dir.path()).unwrap().pending(42).len(), 1);
    std::fs::remove_dir(&file).unwrap();
    let mut miner = miner;
    miner.app.settings.write().await.auto_claim_drops = false;
    miner.journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    miner.recover_claims(&HashMap::new()).await.unwrap();
    assert_eq!(miner.app.history.lock().await.total(), 1);
    miner.campaigns[0].drops[0].mark_claimed(Utc::now());
    miner.recover_claims(&HashMap::new()).await.unwrap();
    miner.recover_claims(&HashMap::new()).await.unwrap();
    assert_eq!(miner.app.history.lock().await.total(), 1);
    assert!(
        ClaimJournal::load(dir.path())
            .unwrap()
            .pending(42)
            .is_empty()
    );
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/gql")
            .count(),
        1
    );
    pool.close().await;
}

#[tokio::test]
async fn journal_must_be_durable_before_remote_claim_and_failed_claims_are_not_history() {
    let server = MockServer::start().await;
    gql_mock(
        &server,
        |_| json!({"data":{"claimDropRewards":{"status":"NOT_ELIGIBLE"}}}),
    )
    .await;
    let (dir, miner, _intent, mut pool) = miner(&server).await;
    let mut notifications = miner.app.notifications.subscribe();
    let mut campaign = miner.campaigns[0].clone();
    campaign.drops[0].claim_id = Some("instance".into());
    let entry = PendingClaim::new(42, &campaign, &campaign.drops[0], &Settings::default());
    let file = dir.path().join("pending_claims.json");
    std::fs::create_dir(&file).unwrap();
    assert_eq!(
        claim(&miner.app, &miner.client, &miner.journal, entry.clone()).await,
        Err(TwitchError::Storage)
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url.path() != "/gql")
    );
    std::fs::remove_dir(&file).unwrap();
    assert_eq!(
        claim(&miner.app, &miner.client, &miner.journal, entry)
            .await
            .unwrap(),
        ClaimOutcome::NotClaimed
    );
    assert_eq!(miner.app.history.lock().await.total(), 0);
    assert!(
        ClaimJournal::load(dir.path())
            .unwrap()
            .pending(42)
            .is_empty()
    );
    assert!(notifications.try_recv().is_err());
    pool.close().await;
}

#[tokio::test]
async fn claim_ready_event_survives_an_older_inventory_request() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].confirmed_at = Some(Utc::now() - chrono::Duration::seconds(2));
    let requested_at = Utc::now() - chrono::Duration::seconds(1);
    miner
        .event(Event::Claim {
            id: "drop-one".into(),
            instance: "ready-instance".into(),
        })
        .await
        .unwrap();
    let inventory = Inventory {
        rejected_account_ids: HashSet::new(),
        awards: HashMap::new(),
        campaigns: vec![
            Campaign::parse(&campaign_json("one"), &HashMap::new(), Utc::now()).unwrap(),
        ],
        status: InventoryStatus::default(),
    };
    miner
        .complete(
            Job::Inventory {
                refresh_sequence: 0,
                result: Ok(inventory),
                requested_at,
            },
            &pool,
        )
        .await
        .unwrap();
    let instance = miner.campaigns[0].drops[0].claim_id.clone();
    pool.close().await;
    assert_eq!(
        instance.as_deref(),
        Some("ready-instance"),
        "late inventory erased the already received account claim ID"
    );
}
