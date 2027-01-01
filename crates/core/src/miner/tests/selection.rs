use super::*;

fn add_other_game(miner: &mut Mining) {
    let mut campaign = miner.campaigns[0].clone();
    campaign.id = "extra".into();
    campaign.drops[0].id = "drop-extra".into();
    campaign.game.id = 2;
    campaign.game.name = "Other".into();
    let mut stream = miner.channels[0].clone();
    stream.identity.id = 20;
    stream.game = Some(campaign.game.clone());
    miner.campaigns.push(campaign);
    miner.channels.push(stream);
}

#[tokio::test]
async fn smart_priority_switches_preserve_the_beacon_interval() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    add_other_game(&mut miner);
    let settings = Settings::default()
        .patched(&json!({
            "games_to_watch":["Rust","Other"], "mining_priority_mode":"smart"
        }))
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    let due = Instant::now() + WATCH_INTERVAL;
    miner.next_watch = due;
    for (drop, next) in [("drop-one", 20), ("drop-extra", 10)] {
        assert!(miner.confirm(drop, 13, &settings));
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(next));
        assert_eq!(miner.next_watch, due);
    }
    pool.close().await;
}

#[tokio::test]
async fn reward_target_switches_games_without_overriding_manual_or_adding_the_game() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let original = select(&mut miner).await;
    add_other_game(&mut miner);
    let settings = original
        .patched(&json!({"reward_target":{"campaign_id":"extra","drop_id":"drop-extra"}}))
        .unwrap();
    miner.manual = Some(ManualSelection::new(10, None));
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    miner.manual = None;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.wanted_items[0].game_name, "Other");
        assert_eq!(state.current_drop.as_ref().unwrap().drop_id, "drop-extra");
    }
    miner.reselect(&original).await;
    assert_eq!(miner.watching, Some(10));
    miner.reselect(&settings).await;
    assert!(miner.confirm("drop-extra", 60, &settings));
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    assert!(!miner.campaigns[1].drops[0].claimed);
    assert_eq!(settings.games_to_watch, ["Rust"]);
    pool.close().await;
}

#[tokio::test]
async fn reward_target_rediscovers_a_game_when_confirmation_clears_the_estimate_ceiling() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner)
        .await
        .patched(&json!({"reward_target":{"campaign_id":"extra","drop_id":"drop-extra"}}))
        .unwrap();
    add_other_game(&mut miner);
    miner.channels.pop();
    for minutes in [12, 13] {
        miner.campaigns[1].drops[0].estimated_minutes = MAX_ESTIMATED_MINUTES;
        assert!(!miner.campaigns[1].can_mine(&settings, Utc::now()));
        assert!(miner.confirm("drop-extra", minutes, &settings));
        assert!(miner.campaigns[1].can_mine(&settings, Utc::now()));
        assert!(miner.channels_dirty);
        miner.channels_dirty = false;
        assert!(miner.confirm("drop-extra", minutes, &settings));
        assert!(!miner.channels_dirty);
    }
    pool.close().await;
}

#[tokio::test]
async fn reward_target_rediscovers_a_skipped_game_when_confirmed_progress_makes_it_fit() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let original = select(&mut miner).await;
    add_other_game(&mut miner);
    miner.channels.pop();
    miner.campaigns[1].drops[0].ends_at = Utc::now() + chrono::Duration::minutes(40);
    let settings = original
        .patched(&json!({
            "skip_insufficient_time":true,
            "reward_target":{"campaign_id":"extra","drop_id":"drop-extra"}
        }))
        .unwrap();
    assert!(!miner.campaigns[1].can_mine(&settings, Utc::now()));
    assert!(miner.confirm("drop-extra", 30, &settings));
    assert!(miner.campaigns[1].can_mine(&settings, Utc::now()));
    assert!(miner.channels_dirty);
    miner.channels_dirty = false;
    assert!(miner.confirm("drop-extra", 30, &settings));
    assert!(!miner.channels_dirty);
    pool.close().await;
}

#[tokio::test]
async fn reward_target_rediscovers_a_selected_campaign_when_only_its_star_was_skipped() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    add_other_game(&mut miner);
    miner.channels.pop();
    miner.channels.resize(
        crate::twitch::channels::MAX_CHANNELS,
        miner.channels[0].clone(),
    );
    let mut star = miner.campaigns[1].drops[0].clone();
    star.id = "star".into();
    star.ends_at = Utc::now() + chrono::Duration::minutes(40);
    miner.campaigns[1].drops.push(star);
    let settings = Settings::default()
        .patched(&json!({
            "games_to_watch":["Rust","Other"], "skip_insufficient_time":true,
            "reward_target":{"campaign_id":"extra","drop_id":"star"}
        }))
        .unwrap();
    assert!(miner.campaigns[1].can_mine(&settings, Utc::now()));
    assert!(miner.confirm("star", 13, &settings));
    assert!(!miner.channels_dirty);
    assert!(miner.confirm("star", 30, &settings));
    assert!(miner.channels_dirty);
    pool.close().await;
}

#[tokio::test]
async fn reward_target_rediscovers_the_saved_queue_after_a_direct_claim() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let original = select(&mut miner).await;
    add_other_game(&mut miner);
    let settings = original
        .patched(&json!({"reward_target":{"campaign_id":"extra","drop_id":"drop-extra"}}))
        .unwrap();
    miner.channels = vec![miner.channels[1].clone(); crate::twitch::channels::MAX_CHANNELS];
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner
        .complete_claim("drop-extra".into(), Utc::now(), false, Instant::now())
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, None);
    assert!(miner.channels_dirty);
    pool.close().await;
}

#[tokio::test]
async fn reward_target_rediscovers_streams_when_a_claim_unlocks_the_only_reward() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings::default()
        .patched(&json!({"reward_target":{"campaign_id":"one","drop_id":"goal"}}))
        .unwrap();
    let mut goal = miner.campaigns[0].drops[0].clone();
    goal.id = "goal".into();
    goal.prerequisites.push("drop-one".into());
    miner.campaigns[0].drops.push(goal);
    miner.campaigns[0].drops[0].confirm(60, Utc::now());
    assert!(!miner.campaigns[0].can_mine(&settings, Utc::now()));
    miner
        .complete_claim("drop-one".into(), Utc::now(), false, Instant::now())
        .await
        .unwrap();
    assert!(miner.channels_dirty);
    assert!(miner.campaigns[0].can_mine(&settings, Utc::now()));
    pool.close().await;
}

#[tokio::test]
async fn smart_priority_refreshes_only_potentially_truncated_channels_on_confirmed_movement() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner)
        .await
        .patched(&json!({"mining_priority_mode":"smart"}))
        .unwrap();
    assert!(miner.confirm("drop-one", 13, &settings));
    assert!(!miner.channels_dirty);
    miner.busy.insert(JobKind::Channels);
    assert!(miner.confirm("drop-one", 14, &settings));
    assert!(miner.channels_dirty);
    miner.channels_dirty = false;
    assert!(miner.confirm("drop-one", 14, &settings));
    assert!(!miner.channels_dirty);
    miner.busy.clear();
    miner.channels.resize(
        crate::twitch::channels::MAX_CHANNELS,
        miner.channels[0].clone(),
    );
    assert!(miner.confirm("drop-one", 15, &settings));
    assert!(miner.channels_dirty);
    pool.close().await;
}

#[tokio::test]
async fn mining_priority_switches_preserve_reports_claim_reconciliation_and_manual_timers() {
    for mode in ["short_events", "ending_soonest", "smart"] {
        let server = MockServer::start().await;
        let (dir, mut miner, intent, mut pool) = miner(&server).await;
        let now = Utc::now();
        miner.campaigns[0].starts_at = now - chrono::Duration::days(3);
        miner.campaigns[0].ends_at = now + chrono::Duration::days(3);
        miner.campaigns[0].drops[0].starts_at = miner.campaigns[0].starts_at;
        miner.campaigns[0].drops[0].ends_at = miner.campaigns[0].ends_at;
        let mut event = Campaign::parse(&campaign_json("event"), &HashMap::new(), now).unwrap();
        event.game.id = 2;
        event.game.name = "Event game".into();
        event.starts_at = miner.campaigns[0].starts_at;
        event.ends_at = miner.campaigns[0].ends_at;
        let mut side = event.drops[0].clone();
        side.id = "side".into();
        side.starts_at = event.starts_at;
        side.ends_at = event.ends_at;
        event.drops[0].starts_at = now;
        event.drops[0].ends_at = now + chrono::Duration::hours(3);
        event.drops.push(side);
        let mut stream = miner.channels[0].clone();
        stream.identity.id = 20;
        stream.game = Some(event.game.clone());
        miner.campaigns.push(event);
        miner.channels.push(stream);
        let manual = Settings::default()
            .patched(&json!({"games_to_watch":["Rust", "Event game"]}))
            .unwrap();
        *miner.app.settings.write().await = manual.clone();
        miner.reselect(&manual).await;
        let old_poll = Instant::now();
        assert_eq!(miner.watching, Some(10));
        miner.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(120))));
        let deadline = miner.manual.unwrap().expires_at;
        let settings = manual
            .patched(&json!({"mining_priority_mode":mode}))
            .unwrap();
        *miner.app.settings.write().await = settings.clone();
        intent.send_modify(|intent| intent.settings += 1);
        miner.apply_intent(&pool).await;
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert_eq!(miner.manual.unwrap().expires_at, deadline);
        assert!(miner.channels_dirty);
        miner.manual = None;
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));
        miner
            .complete(
                Job::Poll {
                    channel: 10,
                    requested_at: old_poll,
                    result: Ok(Some(("drop-one".into(), 59))),
                },
                &pool,
            )
            .await
            .unwrap();
        miner.publish(&settings).await.unwrap();
        assert_eq!(
            miner
                .app
                .snapshot
                .read()
                .await
                .current_drop
                .as_ref()
                .unwrap()
                .drop_id,
            "drop-event"
        );
        assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
        // Twitch, rather than the priority preview, owns the displayed reward.
        miner
            .complete(
                Job::Poll {
                    channel: 20,
                    requested_at: Instant::now(),
                    result: Ok(Some(("side".into(), 15))),
                },
                &pool,
            )
            .await
            .unwrap();
        miner.publish(&settings).await.unwrap();
        assert_eq!(
            miner
                .app
                .snapshot
                .read()
                .await
                .current_drop
                .as_ref()
                .unwrap()
                .drop_id,
            "side"
        );
        let due = miner.next_watch;
        miner.reselect(&settings).await;
        assert_eq!(miner.next_watch, due);
        assert!(miner.confirm("drop-event", 60, &settings));
        miner.campaigns[1].drops[0].claim_id = Some("account-event-instance".into());
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        let old_event_poll = Instant::now() - Duration::from_secs(1);
        miner
            .complete(
                Job::Poll {
                    channel: 20,
                    requested_at: old_event_poll,
                    result: Ok(Some(("drop-event".into(), 59))),
                },
                &pool,
            )
            .await
            .unwrap();
        miner
            .complete(
                Job::Inventory {
                    requested_at: now,
                    refresh_sequence: 0,
                    result: Err(TwitchError::Network),
                },
                &pool,
            )
            .await
            .unwrap();
        miner.publish(&settings).await.unwrap();
        assert_eq!(
            miner
                .app
                .snapshot
                .read()
                .await
                .current_drop
                .as_ref()
                .unwrap()
                .drop_id,
            "drop-one"
        );
        assert!(!miner.campaigns[1].drops[0].claimed);
        assert_eq!(History::load(dir.path()).total(), 0);
        let mut lagging = miner.campaigns.clone();
        lagging[1].drops[0].confirm(50, Utc::now());
        lagging[1].drops[0].claim_id = None;
        miner
            .complete(
                Job::Inventory {
                    requested_at: Utc::now(),
                    refresh_sequence: 0,
                    result: Ok(Inventory {
                        rejected_account_ids: HashSet::new(),
                        campaigns: lagging,
                        awards: HashMap::new(),
                        status: InventoryStatus {
                            available: true,
                            ..InventoryStatus::default()
                        },
                    }),
                },
                &pool,
            )
            .await
            .unwrap();
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert_eq!(miner.campaigns[1].drops[0].confirmed_minutes, 60);
        assert_eq!(
            miner.campaigns[1].drops[0].claim_id.as_deref(),
            Some("account-event-instance")
        );
        assert_eq!(History::load(dir.path()).total(), 0);
        let mut claimed = miner.campaigns.clone();
        claimed[1].drops[0].mark_claimed(Utc::now());
        miner
            .complete(
                Job::Inventory {
                    requested_at: Utc::now(),
                    refresh_sequence: 0,
                    result: Ok(Inventory {
                        rejected_account_ids: HashSet::new(),
                        campaigns: claimed,
                        awards: HashMap::new(),
                        status: InventoryStatus {
                            available: true,
                            ..InventoryStatus::default()
                        },
                    }),
                },
                &pool,
            )
            .await
            .unwrap();
        assert_eq!(History::load(dir.path()).total(), 1);
        assert_eq!(
            History::load(dir.path()).entries(&HistoryFilter::default())[0].id,
            "drop-event"
        );
        assert_eq!(
            miner.app.settings.read().await.games_to_watch,
            manual.games_to_watch
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn insufficient_time_rechecks_active_watch_before_switching_and_preserves_manual() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let mut settings = select(&mut miner).await;
    settings.skip_insufficient_time = true;
    *miner.app.settings.write().await = settings.clone();
    let now = Utc::now();
    miner.campaigns[0].ends_at = now + chrono::Duration::minutes(47);
    let drop = &mut miner.campaigns[0].drops[0];
    drop.inventory_at = Some(now - chrono::Duration::minutes(2));
    drop.confirmed_at = drop.inventory_at;
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Inventory));
    assert_eq!(miner.watching, Some(10));
    miner.jobs.shutdown().await;
    let inventory = Inventory {
        campaigns: miner.campaigns.clone(),
        awards: HashMap::new(),
        rejected_account_ids: HashSet::new(),
        status: InventoryStatus {
            available: true,
            ..Default::default()
        },
    };
    miner
        .complete(
            Job::Inventory {
                result: Ok(inventory),
                requested_at: now,
                refresh_sequence: 0,
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, None);
    assert!(!miner.campaigns[0].drops[0].claimed);
    miner.manual = Some(ManualSelection::new(10, None));
    miner.reselect(&settings).await;
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 10);
    pool.close().await;
}

#[tokio::test]
async fn published_channels_use_mining_eligibility_including_real_special_acls() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let mut unrelated = miner.channels[0].clone();
    unrelated.identity.id = 11;
    unrelated.game.as_mut().unwrap().id = 2;
    unrelated.game.as_mut().unwrap().name = "Other game".into();
    unrelated.acl_based = true;
    miner.channels.push(unrelated.clone());
    miner.publish(&settings).await.unwrap();
    assert_eq!(
        miner
            .app
            .snapshot
            .read()
            .await
            .channels
            .iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        vec![10]
    );
    miner.publish(&Settings::default()).await.unwrap();
    assert!(miner.app.snapshot.read().await.channels.is_empty());
    let mut special = miner.campaigns[0].clone();
    special.id = "special".into();
    special.game.id = 509663;
    special.game.name = "Special Events".into();
    special.allowed_channels = vec![unrelated.identity];
    miner.campaigns.push(special);
    let settings = Settings {
        games_to_watch: vec!["Rust".into(), "Special Events".into()],
        ..settings
    };
    miner.publish(&settings).await.unwrap();
    assert_eq!(miner.app.snapshot.read().await.channels.len(), 2);
    miner.event(Event::Changed(11)).await.unwrap();
    miner.publish(&settings).await.unwrap();
    assert_eq!(miner.app.snapshot.read().await.channels.len(), 1);
    pool.close().await;
}

#[tokio::test]
async fn channel_changes_refresh_during_slow_inventory_and_viewers_only_update_the_channel() {
    let server = MockServer::start().await;
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "VideoPlayerStreamInfoOverlayChannel" => json!({"data":{"user":{"stream":null}}}),
        "DropsHighlightService_AvailableDrops" => {
            json!({"data":{"channel":{"viewerDropCampaigns":[]}}})
        }
        other => panic!("unexpected operation {other}"),
    })
    .await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    miner.publish(&settings).await.unwrap();
    miner.publish = false;
    miner
        .event(Event::Viewers { id: 10, count: 456 })
        .await
        .unwrap();
    assert!(!miner.publish);
    assert_eq!(
        miner.app.snapshot.read().await.channels[0].viewers,
        Some(456)
    );
    miner.event(Event::Changed(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, None);
    miner.refresh_channels.insert(10, Instant::now());
    miner.busy.insert(JobKind::Inventory);
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Update));
    finish_job(&mut miner, &pool).await;
    assert!(!miner.channels[0].online());
    pool.close().await;
}

#[tokio::test]
async fn late_channel_update_cannot_resurrect_offline_stream() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let stale = miner.channels.clone();
    miner.event(Event::Offline(10)).await.unwrap();
    miner
        .complete(
            Job::Update {
                result: Ok(stale),
                requested_at: Instant::now() - Duration::from_secs(1),
            },
            &pool,
        )
        .await
        .unwrap();
    let online = miner.channels[0].online();
    pool.close().await;
    assert!(
        !online,
        "inflight channel query replaced a newer stream-down event"
    );
}

#[tokio::test]
async fn viewer_event_cannot_discard_fresh_category_and_drop_eligibility() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let mut updated = miner.channels.clone();
    updated[0].game.as_mut().unwrap().id = 2;
    updated[0].game.as_mut().unwrap().name = "Different Game".into();
    updated[0].drops_enabled = false;
    let requested_at = Instant::now() - Duration::from_secs(1);
    miner
        .event(Event::Viewers { id: 10, count: 500 })
        .await
        .unwrap();
    miner
        .complete(
            Job::Update {
                result: Ok(updated),
                requested_at,
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    let actual_game = miner.channels[0].game.as_ref().unwrap().id;
    let actual_viewers = miner.channels[0].viewers;
    let watching = miner.watching;
    pool.close().await;
    assert_eq!(actual_viewers, Some(500));
    assert_eq!(
        actual_game, 2,
        "viewer update discarded unrelated fresh stream metadata"
    );
    assert!(
        watching.is_none(),
        "miner kept watching a channel that switched out of the eligible category"
    );
}

#[tokio::test]
async fn channel_choice_during_hourly_reload_is_retained_until_channels_are_ready() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oauth2/validate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(validation()))
        .mount(&server)
        .await;
    for login in ["first", "second"] {
        Mock::given(method("GET"))
            .and(path(format!("/{login}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(format!(r#"{{"beacon_url":"{}/track"}}"#, server.uri())),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/track"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let inventories = Arc::new(AtomicUsize::new(0));
    let count = inventories.clone();
    Mock::given(method("POST")).and(path("/gql")).respond_with(move |request: &wiremock::Request| {
        let body: serde_json::Value = request.body_json().unwrap();
        let handler = |q: &serde_json::Value| match q["operationName"].as_str().unwrap() {
            "PlaybackAccessToken" => json!({"data":{"streamPlaybackAccessToken":null}}),
        "AccountProfile" | "AccountBadges" => json!({"data":null}),
        "Inventory" => json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[campaign_json("one")],"gameEventDrops":[]}}}}),
            "DirectoryPage_Game" => json!({"data":{"game":{"streams":{"edges":[
                {"node":{"id":"b1","broadcaster":{"id":"10","login":"first","displayName":"First"},"game":{"id":"1","name":"Rust"},"viewersCount":100}},
                {"node":{"id":"b2","broadcaster":{"id":"11","login":"second","displayName":"Second"},"game":{"id":"1","name":"Rust"},"viewersCount":50}}
            ]}}}}),
            "DropCurrentSessionContext" => json!({"data":{"currentUser":{"dropCurrentSession":{"dropID":"drop-one","currentMinutesWatched":12}}}}),
            _ => unreachable!(),
        };
        let delayed = body["operationName"] == "Inventory" && count.fetch_add(1, Ordering::SeqCst) >= 1;
        let value = body.as_array().map_or_else(|| handler(&body), |batch| serde_json::Value::Array(batch.iter().map(handler).collect()));
        let response = ResponseTemplate::new(200).set_body_json(value);
        if delayed { response.set_delay(Duration::from_millis(750)) } else { response }
    }).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, commands) = App::open(dir.path().to_owned()).unwrap();
    app.settings.write().await.games_to_watch = vec!["Rust".into()];
    session().save(dir.path()).unwrap();
    let owner = Miner {
        app: app.clone(),
        commands,
        endpoints: Endpoints::mock(&server.uri()),
    };
    let worker = tokio::spawn(owner.run());
    tokio::time::timeout(Duration::from_secs(5), async {
        while app.snapshot.read().await.channels.len() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let checked_before = app.snapshot.read().await.inventory_status.checked_at;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3601)).await;
    tokio::time::resume();
    tokio::time::timeout(Duration::from_secs(5), async {
        while inventories.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        app.snapshot
            .read()
            .await
            .channels
            .iter()
            .any(|c| c.id == 11)
    );
    app.command(Command::SelectChannel(11, None, 0))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = app.snapshot.read().await;
            if state.channels.len() == 2 && state.inventory_status.checked_at > checked_before {
                break;
            }
            drop(state);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let state = app.snapshot.read().await.clone();
    app.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        state.manual_mode.active,
        "accepted channel choice vanished during hourly reload"
    );
    assert!(state.channels.iter().any(|c| c.id == 11 && c.watching));
}
