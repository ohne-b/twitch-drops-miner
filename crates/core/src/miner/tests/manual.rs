use super::*;

#[tokio::test]
async fn manual_offline_waits_and_cache_clear_and_refresh_setting_preserve_user_data() {
    let server = MockServer::start().await;
    let (dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    session().save(dir.path()).unwrap();
    miner.app.data.save_settings(&settings).unwrap();
    let mut alternate = miner.channels[0].clone();
    alternate.identity.id = 11;
    miner.channels.push(alternate);
    intent.send_modify(|v| v.select(WatchTarget::Channel(10, None)));
    miner.apply_intent(&pool).await;
    assert_eq!(miner.manual, Some(ManualSelection::new(10, None)));
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, None);
    assert!(miner.manual.is_some());
    miner.event(Event::Changed(10)).await.unwrap();
    assert!(miner.refresh_channels[&10] <= Instant::now() + Duration::from_secs(2));
    miner.campaigns[0].drops[0].ends_at = Utc::now() + chrono::Duration::seconds(10);
    miner.set_transition();
    assert!(miner.next_transition.unwrap() <= Utc::now() + chrono::Duration::seconds(10));
    miner
        .app
        .settings
        .write()
        .await
        .minimum_refresh_interval_minutes = 1;
    intent.send_modify(|v| v.settings += 1);
    miner.apply_intent(&pool).await;
    assert_eq!(
        miner.next_refresh,
        miner.last_inventory + Duration::from_secs(60)
    );
    let epoch = miner.epoch;
    intent.send_modify(|v| v.request_refresh(true));
    miner.apply_intent(&pool).await;
    assert!(miner.refresh);
    assert!(miner.channels.is_empty());
    assert!(miner.campaigns.is_empty());
    assert!(miner.manual.is_none());
    assert_ne!(miner.epoch, epoch);
    assert_eq!(Session::load(dir.path()).unwrap().unwrap().user_id, 42);
    assert_eq!(
        miner.app.data.settings().unwrap().games_to_watch,
        vec!["Rust"]
    );
    pool.close().await;
}

#[tokio::test]
async fn cache_clear_supersedes_only_earlier_manual_requests_when_commands_coalesce() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let resolved = external_channel(&miner);
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    let revision = intent.borrow().manual_revision;
    intent.send_modify(|v| v.request_refresh(true));
    miner.apply_intent(&pool).await;
    assert!(miner.lookup.is_none());
    assert!(miner.manual_pending.is_none());
    miner
        .complete_lookup(revision, Instant::now(), Ok(Some(resolved)), &pool)
        .unwrap();
    assert!(miner.manual.is_none());
    assert!(miner.channels.is_empty());

    intent.send_modify(|v| v.request_refresh(true));
    intent.send_modify(|v| v.select(WatchTarget::Login("new_streamer".into(), None)));
    intent.send_modify(|v| v.request_refresh(false));
    // An old discovery may already be completing when these commands reach the worker.
    miner.replace_channels(Vec::new(), Instant::now(), &pool);
    assert!(!miner.channels_loaded);
    miner.apply_intent(&pool).await;
    assert_eq!(miner.manual_pending.as_deref(), Some("new_streamer"));
    assert_eq!(
        miner.lookup,
        Some(("new_streamer".into(), intent.borrow().manual_revision))
    );
    pool.close().await;
}

fn external_channel(miner: &Mining) -> Channel {
    let mut channel = miner.channels[0].clone();
    channel.identity = ChannelIdentity {
        id: 999,
        login: "extra_streamer".into(),
        name: "Extra Streamer".into(),
    };
    channel
}

#[tokio::test]
async fn manual_watch_does_not_wait_for_or_write_settings() {
    let server = MockServer::start().await;
    let (dir, mut miner, intent, mut pool) = miner(&server).await;
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    miner.apply_intent(&pool).await;
    let slot = miner.app.settings_slot.clone();
    let _permit = slot.acquire().await.unwrap();
    let resolved = external_channel(&miner);
    tokio::time::timeout(
        Duration::from_secs(1),
        miner.complete(
            Job::Manual {
                revision: 1,
                requested_at: Instant::now(),
                result: Box::new(Ok(Some(resolved))),
            },
            &pool,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(miner.manual.is_some());
    assert!(!dir.path().join("settings.json").exists());
    assert!(miner.app.data.settings().unwrap().games_to_watch.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn renewal_keeps_pending_requests_and_restores_confirmed_channel_after_failed_replacement() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    miner.apply_intent(&pool).await;
    let pending = miner.resume();
    let (_other_dir, mut renewed, _other_intent, mut other_pool) = self::miner(&server).await;
    renewed.restore(&pending);
    assert_eq!(renewed.lookup, Some(("extra_streamer".into(), 1)));
    assert_eq!(renewed.manual_pending.as_deref(), Some("extra_streamer"));
    let resolved = external_channel(&miner);
    miner
        .complete(
            Job::Manual {
                revision: 1,
                requested_at: Instant::now(),
                result: Box::new(Ok(Some(resolved))),
            },
            &pool,
        )
        .await
        .unwrap();
    intent.send_modify(|v| v.select(WatchTarget::Login("missing".into(), None)));
    miner.apply_intent(&pool).await;
    miner
        .complete(
            Job::Manual {
                revision: 2,
                requested_at: Instant::now(),
                result: Box::new(Ok(None)),
            },
            &pool,
        )
        .await
        .unwrap();
    let saved = miner.resume();
    assert_eq!(
        saved.channel.as_ref().unwrap().identity.login,
        "extra_streamer"
    );
    assert!(saved.lookup.is_none());
    renewed.channels.clear();
    renewed.restore(&saved);
    renewed.intent = intent.subscribe();
    renewed.app = miner.app.clone();
    renewed.channels_loaded = false;
    assert!(!renewed.channels[0].online());
    assert_eq!(renewed.manual_pending, None);
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "VideoPlayerStreamInfoOverlayChannel" => {
            assert_eq!(q["variables"]["channel"], "extra_streamer");
            json!({"data":{"user":{"id":"999","displayName":"Extra Streamer","stream":{"id":"fresh"},"broadcastSettings":{"game":{"id":"1","name":"Rust"}}}}})
        },
        "DropsHighlightService_AvailableDrops" => json!({"data":{"channel":{"viewerDropCampaigns":[{"id":"one"}]}}}),
        "DirectoryPage_Game" => json!({"data":{"game":{"streams":{"edges":[]}}}}),
        other => panic!("unexpected operation {other}"),
    }).await;
    renewed.channels_dirty = true;
    let settings = renewed.app.settings.read().await.clone();
    renewed.schedule(&settings).await;
    finish_job(&mut renewed, &other_pool).await;
    renewed.reselect(&settings).await;
    assert_eq!(renewed.manual, Some(ManualSelection::new(999, None)));
    assert_eq!(renewed.watching, Some(999));
    pool.close().await;
    other_pool.close().await;
}

#[tokio::test]
async fn manual_mode_waits_for_fresh_stream_but_lookup_never_waits_for_inventory() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    miner.manual = Some(ManualSelection::new(10, None));
    let fresh = miner.channels[0].clone();
    miner.event(Event::Changed(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.manual, Some(ManualSelection::new(10, None)));
    assert_eq!(miner.watching, None);
    miner.refresh_channels.insert(10, Instant::now());
    miner
        .complete(
            Job::Update {
                result: Err(TwitchError::Network),
                requested_at: Instant::now(),
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.refresh_channels.contains_key(&10));
    miner.reselect(&settings).await;
    assert_eq!(miner.manual, Some(ManualSelection::new(10, None)));
    miner
        .complete(
            Job::Update {
                result: Ok(vec![fresh]),
                requested_at: Instant::now(),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.manual, Some(ManualSelection::new(10, None)));
    assert_eq!(miner.watching, Some(10));
    miner.campaigns.clear();
    miner.watching = None;
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    miner.apply_intent(&pool).await;
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "VideoPlayerStreamInfoOverlayChannel" => json!({"data":{"user":{"id":"999","displayName":"Extra Streamer","stream":{"id":"live"},"broadcastSettings":{"game":{"id":"1","name":"Rust"}}}}}),
        "DropsHighlightService_AvailableDrops" => json!({"data":{"channel":{"viewerDropCampaigns":[{"id":"one"}]}}}),
        other => panic!("unexpected operation {other}"),
    }).await;
    miner.channels_dirty = false;
    miner.busy.insert(JobKind::Inventory); // A subsequent scan must not delay the lookup.
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Manual));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.manual, Some(ManualSelection::new(999, None)));
    assert_eq!(miner.watching, Some(999));
    assert!(miner.manual_error.is_none());
    pool.close().await;
}

#[tokio::test]
async fn manual_channel_preserves_settings_and_survives_catalog_rebuilds() {
    let server = MockServer::start().await;
    let (dir, mut miner, intent, mut pool) = miner(&server).await;
    miner.app.settings.write().await.games_to_watch = vec!["Other game".into()];
    miner
        .app
        .settings
        .write()
        .await
        .minimum_refresh_interval_minutes = 17;
    let inventory = miner.campaigns.clone();
    let requested_at = Instant::now();
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    miner.apply_intent(&pool).await;
    let resolved = external_channel(&miner);
    miner
        .complete(
            Job::Manual {
                revision: 1,
                requested_at,
                result: Box::new(Ok(Some(resolved))),
            },
            &pool,
        )
        .await
        .unwrap();
    let settings = miner.app.settings.read().await.clone();
    assert_eq!(settings.games_to_watch, ["Other game"]);
    assert_eq!(settings.minimum_refresh_interval_minutes, 17);
    assert!(!dir.path().join("settings.json").exists());
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    miner
        .complete(
            Job::Channels {
                requested_at,
                result: Ok(vec![]),
            },
            &pool,
        )
        .await
        .unwrap();
    assert_eq!(miner.channels[0].identity.id, 999);
    miner
        .complete(
            Job::Inventory {
                refresh_sequence: 0,
                requested_at: Utc::now(),
                result: Ok(Inventory {
                    rejected_account_ids: HashSet::new(),
                    campaigns: inventory,
                    awards: HashMap::new(),
                    status: InventoryStatus::default(),
                }),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    miner.publish(&settings).await.unwrap();
    assert!(miner.app.snapshot.read().await.manual_mode.active);
    pool.close().await;
}

#[tokio::test]
async fn manual_lookup_rejects_stale_results_but_accepts_offline_and_ineligible_channels() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let requested_at = Instant::now();
    intent.send_modify(|v| v.manual_revision = 2);
    let resolved = external_channel(&miner);
    miner
        .complete(
            Job::Manual {
                revision: 1,
                requested_at,
                result: Box::new(Ok(Some(resolved))),
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.manual.is_none());
    assert_eq!(miner.channels.len(), 1);
    let resolved = miner.channels[0].clone();
    miner.event(Event::Offline(10)).await.unwrap();
    assert_eq!(
        miner.finish_manual(Ok(Some(resolved)), requested_at, None),
        None
    );
    assert!(
        !miner.channels[0].online(),
        "late lookup cannot restore the offline stream"
    );
    assert_eq!(miner.manual.unwrap().channel, 10);
    for restricted in [false, true] {
        miner.campaigns[0].allowed_channels = if restricted {
            vec![miner.channels[0].identity.clone()]
        } else {
            vec![]
        };
        let settings = Settings {
            drop_name_blacklist: vec!["reward".into()],
            ..Settings::default()
        };
        let mut resolved = external_channel(&miner);
        resolved.broadcast_id = Some("manual-live".into());
        resolved.game = None;
        resolved.drops_enabled = false;
        assert_eq!(
            miner.finish_manual(Ok(Some(resolved)), Instant::now(), None),
            None
        );
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(999));
        miner.publish(&settings).await.unwrap();
        assert!(miner.app.snapshot.read().await.current_drop.is_none());
    }
    assert!(miner.app.data.settings().unwrap().games_to_watch.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn manual_unknown_stream_sends_beacons_without_catalog_or_selection_and_stops_on_exit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/extra_streamer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(r#"{{"beacon_url":"{}/track"}}"#, server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/track"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut resolved = external_channel(&miner);
    resolved.drops_enabled = false;
    resolved.game = None;
    miner.campaigns.clear();
    intent.send_modify(|v| v.select(WatchTarget::Login("extra_streamer".into(), None)));
    miner.apply_intent(&pool).await;
    miner
        .complete(
            Job::Manual {
                revision: 1,
                requested_at: Instant::now(),
                result: Box::new(Ok(Some(resolved))),
            },
            &pool,
        )
        .await
        .unwrap();
    let settings = Settings::default();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.channels.len(), 1);
        assert!(state.channels[0].watching);
        assert!(state.current_drop.is_none());
        assert!(state.manual_mode.expires_at.is_none());
    }
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    finish_job(&mut miner, &pool).await;
    assert!(miner.next_watch > Instant::now() + Duration::from_secs(58));
    intent.send_modify(|v| v.select(WatchTarget::Automatic));
    miner.apply_intent(&pool).await;
    miner.reselect(&settings).await;
    assert!(miner.watching.is_none());
    assert!(miner.manual.is_none());
    miner.channels_dirty = false;
    miner.next_watch = Instant::now();
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
    assert!(miner.app.data.settings().unwrap().games_to_watch.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn manual_timer_survives_renewal_and_expiry_restores_auto_without_replaying_the_request() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    tokio::time::pause();
    let mut resolved = external_channel(&miner);
    resolved.game = None;
    resolved.drops_enabled = false;
    intent.send_modify(|v| {
        v.select(WatchTarget::Login(
            "extra_streamer".into(),
            Some(Duration::from_secs(60)),
        ))
    });
    miner.apply_intent(&pool).await;
    miner
        .complete(
            Job::Manual {
                revision: 1,
                requested_at: Instant::now(),
                result: Box::new(Ok(Some(resolved.clone()))),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    let deadline = miner.manual.unwrap().expires_at.unwrap();
    tokio::time::advance(Duration::from_secs(30)).await;
    let saved = miner.resume();
    assert_eq!(saved.manual.unwrap().expires_at, Some(deadline));
    miner.channels.clear();
    miner.restore(&saved);
    assert!(!miner.channels[0].online());
    assert_eq!(miner.manual.unwrap().expires_at, Some(deadline));
    miner
        .complete(
            Job::Update {
                requested_at: Instant::now(),
                result: Ok(vec![resolved.clone()]),
            },
            &pool,
        )
        .await
        .unwrap();
    let mut automatic = resolved;
    automatic.identity.id = 10;
    automatic.game = Some(miner.campaigns[0].game.clone());
    automatic.drops_enabled = true;
    miner.channels.push(automatic);
    tokio::time::advance(Duration::from_secs(29)).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    tokio::time::advance(Duration::from_secs(1)).await;
    miner.reselect(&settings).await;
    assert!(miner.manual.is_none());
    assert_eq!(miner.watching, Some(10));
    let expired = miner.resume();
    miner.restore(&expired);
    miner.apply_intent(&pool).await;
    assert!(miner.manual.is_none());
    assert!(miner.lookup.is_none());
    pool.close().await;
}

#[tokio::test]
async fn cancelled_timed_lookup_is_either_pending_or_consumed_never_both() {
    let server = MockServer::start().await;
    for cancel_before in [true, false] {
        let (_dir, mut miner, intent, mut pool) = miner(&server).await;
        intent.send_modify(|v| {
            v.select(WatchTarget::Login(
                "extra_streamer".into(),
                Some(Duration::from_secs(60)),
            ))
        });
        miner.apply_intent(&pool).await;
        let resolved = external_channel(&miner);
        let app = miner.app.clone();
        let held = app.settings.write().await;
        let cancelled = miner.client.http.cancel.clone();
        {
            let complete = miner.complete(
                Job::Manual {
                    revision: 1,
                    requested_at: Instant::now(),
                    result: Box::new(Ok(Some(resolved))),
                },
                &pool,
            );
            tokio::pin!(complete);
            tokio::select! {
                _ = &mut complete => panic!("settings read should be blocked"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            if cancel_before {
                cancelled.cancel();
            }
            drop(held);
            let result = complete.await;
            assert_eq!(
                result,
                if cancel_before {
                    Err(TwitchError::Cancelled)
                } else {
                    Ok(())
                }
            );
            cancelled.cancel();
        }
        let saved = miner.resume();
        if cancel_before {
            assert!(saved.manual.is_none());
            assert_eq!(saved.lookup, Some(("extra_streamer".into(), 1)));
        } else {
            assert!(saved.manual.unwrap().expires_at.is_some());
            assert!(
                saved.lookup.is_none(),
                "a consumed timed request must not restart its timer"
            );
            miner.restore(&saved);
            assert_eq!(
                miner.manual.unwrap().expires_at,
                saved.manual.unwrap().expires_at
            );
            assert!(miner.lookup.is_none());
        }
        pool.close().await;
    }
}

#[tokio::test]
async fn manual_progress_requires_twitch_evidence_and_never_invents_estimates() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings::default();
    miner.manual = Some(ManualSelection::new(10, None));
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert!(miner.app.snapshot.read().await.current_drop.is_none());
    let estimate = miner.campaigns[0].drops[0].estimated_minutes;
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
    assert_eq!(miner.campaigns[0].drops[0].estimated_minutes, estimate);
    miner
        .complete(
            Job::Poll {
                channel: 10,
                requested_at: Instant::now(),
                result: Ok(Some(("drop-one".into(), 24))),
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
            .confirmed_minutes,
        24
    );
    assert!(miner.app.data.settings().unwrap().games_to_watch.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn initially_offline_manual_channel_waits_with_its_timer_and_starts_when_live() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let saved = miner.app.data.settings().unwrap();
    let mut offline = external_channel(&miner);
    offline.broadcast_id = None;
    offline.game = None;
    offline.avatar_url = Some("https://static-cdn.jtvnw.net/channel.png".into());
    let timer = Duration::from_secs(600);
    intent.send_modify(|v| {
        v.select(WatchTarget::Login(
            offline.identity.login.clone(),
            Some(timer),
        ))
    });
    miner.apply_intent(&pool).await;
    miner
        .complete(
            Job::Manual {
                revision: intent.borrow().manual_revision,
                requested_at: Instant::now(),
                result: Box::new(Ok(Some(offline))),
            },
            &pool,
        )
        .await
        .unwrap();
    let deadline = miner.manual.unwrap().expires_at.unwrap();
    miner.reselect(&settings).await;
    assert!(
        miner.watching.is_none(),
        "another live automatic channel cannot replace the offline selection"
    );
    assert!(miner.watch_channel(&settings).is_none());
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert!(state.manual_mode.active);
        assert_eq!(state.manual_mode.channel_id, Some(999));
        assert!(state.manual_mode.error.is_none());
        assert!(state.current_drop.is_none());
        let channel = state
            .channels
            .iter()
            .find(|channel| channel.id == 999)
            .unwrap();
        assert!(!channel.online && !channel.watching);
        assert!(channel.avatar_url.is_some());
    }
    // The id path must accept the same offline identity too.
    intent.send_modify(|v| v.select(WatchTarget::Channel(999, Some(timer))));
    miner.apply_intent(&pool).await;
    assert_eq!(miner.manual.unwrap().channel, 999);
    assert!(miner.manual_error.is_none());
    let id_deadline = miner.manual.unwrap().expires_at.unwrap();
    assert!(id_deadline >= deadline);
    miner.event(Event::Changed(999)).await.unwrap();
    assert!(miner.refresh_channels.contains_key(&999));
    let mut live = miner
        .channels
        .iter()
        .find(|channel| channel.identity.id == 999)
        .unwrap()
        .clone();
    live.broadcast_id = Some("new-stream".into());
    let requested_at = miner.refresh_channels[&999];
    miner
        .complete(
            Job::Update {
                result: Err(TwitchError::InvalidResponse),
                requested_at,
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(
        miner.refresh_channels.contains_key(&999),
        "failed stream reads must keep their scheduled retry"
    );
    assert_eq!(miner.manual.unwrap().expires_at, Some(id_deadline));
    assert!(miner.watching.is_none());
    miner
        .complete(
            Job::Update {
                result: Ok(vec![live]),
                requested_at,
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(999));
    assert_eq!(miner.manual.unwrap().expires_at, Some(id_deadline));
    assert!(miner.watch_channel(&settings).is_some());
    assert_eq!(
        miner.app.data.settings().unwrap().games_to_watch,
        saved.games_to_watch
    );
    pool.close().await;
}
