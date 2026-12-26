use super::*;

#[tokio::test]
async fn authenticated_inventory_failure_keeps_login_and_recovers_only_after_success() {
    let server = MockServer::start().await;
    let (_dir, mut mining, _intent, mut pool) = miner(&server).await;
    session::publish_login(
        &mining.app,
        Login {
            user_id: Some(42),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        mining.app.snapshot.read().await.mining.state,
        crate::dto::MiningState::Discovering
    );
    mining
        .complete(
            Job::Inventory {
                result: Err(TwitchError::Network),
                requested_at: Utc::now(),
                refresh_sequence: 0,
            },
            &pool,
        )
        .await
        .unwrap();
    {
        let snapshot = mining.app.snapshot.read().await;
        assert_eq!(snapshot.login.user_id, Some(42));
        assert_ne!(
            snapshot.mining.state,
            crate::dto::MiningState::AccountRequired
        );
        assert!(!snapshot.activity.last().unwrap().recovered);
    }
    mining
        .complete(Job::Notification(Ok(())), &pool)
        .await
        .unwrap();
    assert!(
        !mining
            .app
            .snapshot
            .read()
            .await
            .activity
            .last()
            .unwrap()
            .recovered
    );
    mining
        .complete(
            Job::Inventory {
                result: Ok(Inventory {
                    campaigns: vec![],
                    awards: HashMap::new(),
                    rejected_account_ids: HashSet::new(),
                    status: InventoryStatus {
                        available: true,
                        ..Default::default()
                    },
                }),
                requested_at: Utc::now(),
                refresh_sequence: 0,
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(
        mining
            .app
            .snapshot
            .read()
            .await
            .activity
            .last()
            .unwrap()
            .recovered
    );
    pool.close().await;
}

#[tokio::test]
async fn partial_inventory_matches_progress_by_campaign_and_keeps_missing_records_in_order() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let requested = Utc::now();
    let campaign = |id| Campaign::parse(&campaign_json(id), &HashMap::new(), requested).unwrap();
    let mut second = campaign("second");
    second.drops[0].id = "drop-one".into();
    let mut third = campaign("third");
    third.drops[0].inventory_at = Some(requested - chrono::Duration::minutes(10));
    miner.campaigns[0].drops[0].confirm(31, requested + chrono::Duration::seconds(1));
    miner.campaigns.extend([second.clone(), third.clone()]);
    miner.unclaimed_inventory.insert("gone".into(), requested);
    miner
        .complete(
            Job::Inventory {
                result: Ok(Inventory {
                    campaigns: vec![second, campaign("one")],
                    status: InventoryStatus::default(),
                    awards: HashMap::new(),
                    rejected_account_ids: HashSet::new(),
                }),
                requested_at: requested,
                refresh_sequence: 0,
            },
            &pool,
        )
        .await
        .unwrap();
    assert_eq!(
        miner
            .campaigns
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["second", "one", "third"]
    );
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
    assert_eq!(miner.campaigns[1].drops[0].confirmed_minutes, 31);
    assert_eq!(
        miner.campaigns[2].drops[0].inventory_at,
        third.drops[0].inventory_at
    );
    assert!(!miner.unclaimed_inventory.contains_key("gone"));
    pool.close().await;
}

#[tokio::test]
async fn refresh_finishes_after_publication_and_partial_or_failed_requests_keep_known_campaigns() {
    let server = MockServer::start().await;
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "Inventory" => json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[campaign_json("one")],"gameEventDrops":[]}}}}),
        other => panic!("unexpected operation {other}"),
    }).await;
    let mut public = campaign_json("public");
    public["allow"] = json!({"isEnabled":false});
    public["timeBasedDrops"][0]["preconditionDrops"] = serde_json::Value::Null;
    Mock::given(method("GET"))
        .and(path("/catalog"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "refreshedAt":Utc::now().to_rfc3339(),
            "games":[{"rewards":[public]}]
        })))
        .mount(&server)
        .await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    intent.send_modify(|v| v.refresh += 1);
    miner.apply_intent(&pool).await;
    miner.schedule(&Settings::default()).await;
    assert_eq!(
        miner.app.snapshot.read().await.inventory_refresh.state,
        RefreshState::Refreshing
    );
    intent.send_modify(|v| v.refresh += 1);
    miner.apply_intent(&pool).await;
    assert!(
        !miner.refresh,
        "a repeated request should join the in-flight inventory job"
    );
    finish_job(&mut miner, &pool).await;
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.inventory_refresh.state, RefreshState::Refreshed);
        assert!(state.inventory_refresh.error.is_none());
        assert!(state.inventory_status.available);
        assert!(state.campaigns.iter().any(|c| c.id == "one"));
        assert!(state.campaigns.iter().any(|c| c.id == "public"));
    }
    let (sequence, _) = miner.app.begin_inventory_refresh().await;
    miner
        .complete(
            Job::Inventory {
                result: Ok(Inventory {
                    rejected_account_ids: HashSet::new(),
                    campaigns: vec![],
                    status: InventoryStatus {
                        available: false,
                        checked_at: Some(Utc::now()),
                        catalog_updated_at: None,
                    },
                    awards: HashMap::new(),
                }),
                requested_at: Utc::now(),
                refresh_sequence: sequence,
            },
            &pool,
        )
        .await
        .unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.inventory_refresh.state, RefreshState::Refreshed);
        assert!(state.inventory_refresh.error.is_none());
        assert!(!state.inventory_status.available);
    }
    assert_eq!(
        miner.campaigns.len(),
        2,
        "partial responses must not erase still-active metadata"
    );
    let (sequence, _) = miner.app.begin_inventory_refresh().await;
    miner
        .complete(
            Job::Inventory {
                result: Err(TwitchError::Network),
                requested_at: Utc::now(),
                refresh_sequence: sequence,
            },
            &pool,
        )
        .await
        .unwrap();
    assert_eq!(
        miner.app.snapshot.read().await.inventory_refresh.state,
        RefreshState::Failed
    );
    assert_eq!(miner.campaigns.len(), 2);
    let (sequence, _) = miner.app.begin_inventory_refresh().await;
    miner
        .complete(
            Job::Inventory {
                result: Ok(Inventory {
                    rejected_account_ids: HashSet::new(),
                    campaigns: vec![],
                    status: InventoryStatus {
                        available: true,
                        checked_at: Some(Utc::now()),
                        catalog_updated_at: None,
                    },
                    awards: HashMap::new(),
                }),
                requested_at: Utc::now(),
                refresh_sequence: sequence,
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(
        miner.campaigns.is_empty(),
        "a complete empty result is authoritative"
    );
    let (sequence, _) = miner.app.begin_inventory_refresh().await;
    reset_session(&miner.app).await;
    miner.app.finish_inventory_refresh(sequence, None).await;
    assert_eq!(
        miner.app.snapshot.read().await.inventory_refresh.state,
        RefreshState::Idle
    );
    pool.close().await;
}

#[tokio::test]
async fn successful_inventory_refresh_recovers_stalled_public_and_retained_rewards() {
    for retained in [false, true] {
        for confirmed in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/track"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
            let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
            let settings = select(&mut miner).await;
            if !confirmed {
                let drop = &mut miner.campaigns[0].drops[0];
                drop.confirmed_minutes = 0;
                drop.confirmed_at = None;
            }
            let before = miner.campaigns[0].drops[0].clone();
            for _ in 0..MAX_ESTIMATED_MINUTES {
                miner
                    .complete(
                        Job::Poll {
                            channel: 10,
                            requested_at: Instant::now(),
                            result: Ok(None),
                        },
                        &pool,
                    )
                    .await
                    .unwrap();
            }
            miner.reselect(&settings).await;
            assert!(miner.watching.is_none());
            miner
                .complete(
                    Job::Inventory {
                        result: Err(TwitchError::Network),
                        requested_at: Utc::now(),
                        refresh_sequence: 0,
                    },
                    &pool,
                )
                .await
                .unwrap();
            assert_eq!(
                miner.campaigns[0].drops[0].estimated_minutes,
                MAX_ESTIMATED_MINUTES
            );
            let mut raw = campaign_json("one");
            raw["timeBasedDrops"][0]["self"] = serde_json::Value::Null;
            let fresh = Campaign::parse(&raw, &HashMap::new(), Utc::now()).unwrap();
            miner
                .complete(
                    Job::Inventory {
                        result: Ok(Inventory {
                            rejected_account_ids: HashSet::new(),
                            campaigns: if retained { vec![] } else { vec![fresh] },
                            awards: HashMap::new(),
                            status: InventoryStatus {
                                available: !retained,
                                ..InventoryStatus::default()
                            },
                        }),
                        requested_at: Utc::now(),
                        refresh_sequence: 0,
                    },
                    &pool,
                )
                .await
                .unwrap();
            let drop = &miner.campaigns[0].drops[0];
            assert_eq!(drop.estimated_minutes, 0);
            assert_eq!(drop.confirmed_minutes, before.confirmed_minutes);
            assert_eq!(drop.confirmed_at, before.confirmed_at);
            assert!(!drop.claimed);
            miner.reselect(&settings).await;
            assert_eq!(miner.watching, Some(10));
            miner.channels[0].beacon_url = Some(format!("{}/track", server.uri()).parse().unwrap());
            miner.schedule(&settings).await;
            finish_job(&mut miner, &pool).await;
            assert!(
                miner.poll_at.is_some(),
                "watching did not resume after recovery"
            );
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn completed_archives_and_subscription_only_campaigns_never_become_live_mining_inventory() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].mark_claimed(Utc::now());
    miner.publish(&Settings::default()).await.unwrap();
    miner.campaigns.clear();
    let mut subscription = campaign_json("sub");
    subscription["timeBasedDrops"][0]["requiredMinutesWatched"] = 0.into();
    miner
        .campaigns
        .push(Campaign::parse(&subscription, &HashMap::new(), Utc::now()).unwrap());
    let settings = select(&mut miner).await;
    miner.publish(&settings).await.unwrap();
    let state = miner.app.snapshot.read().await;
    assert_eq!(state.campaigns.len(), 1);
    assert!(state.campaigns[0].finished);
    assert!(state.wanted_items.is_empty());
    assert!(state.current_drop.is_none());
    assert!(miner.watching.is_none());
    pool.close().await;
}
