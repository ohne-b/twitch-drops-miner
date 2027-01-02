use super::*;
use crate::{dto::MiningState, twitch::channels::MAX_CHANNELS};

pub(super) async fn with_streamers(miner: &mut Mining, pool: &PubSub) -> Settings {
    let settings = Settings::default()
        .patched(&json!({
            "games_to_watch": ["Rust"],
            "mining_priority_mode": "smart",
            "streamers_to_watch": [
                {"id":20,"login":"first","name":"First"},
                {"id":10,"login":"streamer","name":"Streamer"}
            ]
        }))
        .unwrap();
    miner
        .app
        .change_settings(|_| Ok(settings.clone()))
        .await
        .unwrap();
    miner.sync_channel_source(&settings, pool);
    let mut live = miner.streamers.clone();
    live[0].broadcast_id = Some("stream2".into());
    live[1].broadcast_id = miner.channels[0].broadcast_id.clone();
    miner.update_channels(live, Instant::now(), Source::Streamers, &settings);
    miner.reselect(&settings).await;
    settings
}

#[tokio::test]
async fn drops_keeps_rewards_queued_during_fallback_and_returns_on_live_evidence() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    let drops = miner.channels.clone();
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.mining.channel_id, Some(10));
        assert!(!state.mining.watchtime && state.current_drop.is_some());
        assert_eq!(state.channels.len(), 2);
        assert!(state.channels[0].drops_enabled && !state.channels[0].watchtime_only);
        assert!(state.channels[1].watchtime_only);
    }
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.mining.channel_id, Some(20));
        assert!(state.mining.watchtime && state.current_drop.is_none());
        assert_eq!(state.mining.state, MiningState::Watching);
        assert!(!state.wanted_items.is_empty());
        assert!(state.channels.iter().all(|c| c.watchtime_only));
    }

    // A durable claim can settle during fallback and must not pause beacons.
    miner.claim_wait = Some(("prior".into(), Instant::now(), 0));
    miner.reselect(&settings).await;
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 20);
    assert!(miner.claim_wait.is_none());
    miner.replace_channels(drops, Instant::now(), &pool);
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    let state = miner.app.snapshot.read().await;
    assert_eq!(state.mining.channel_id, Some(10));
    assert!(!state.mining.watchtime && state.current_drop.is_some());
    drop(state);
    pool.close().await;
}

#[tokio::test]
async fn same_broadcast_switches_roles_without_extra_beacons_or_stale_progress() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.event(Event::Offline(20)).await.unwrap();
    let old = Instant::now();
    let due = old + WATCH_INTERVAL;
    miner.next_watch = due;
    miner.poll_at = Some(old);
    miner.last_progress = Some(("drop-one".into(), old));
    miner.spawn(JobKind::Poll, std::future::pending());
    miner.channels[0].drops_enabled = false;
    miner.reselect(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert_eq!(miner.watching, Some(10));
    assert!(miner.watch_source == Source::Streamers);
    assert!(miner.last_progress.is_none() && miner.poll_at.is_none());
    assert_eq!(miner.next_watch, due);
    assert!(miner.active_drop(&settings, Utc::now()).is_none());
    miner.apply_poll(
        10,
        Instant::now(),
        Some(&("drop-one".into(), 42)),
        &settings,
        Instant::now(),
    );
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
    miner.channels[0].drops_enabled = true;
    miner.reselect(&settings).await;
    miner.apply_poll(
        10,
        old,
        Some(&("drop-one".into(), 42)),
        &settings,
        Instant::now(),
    );
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
    assert!(miner.watch_source == Source::Drops);
    assert_eq!(miner.next_watch, due);
    assert!(miner.active_drop(&settings, Utc::now()).is_some());
    pool.close().await;
}

#[tokio::test]
async fn manual_waits_and_list_edits_do_not_cancel_directory_or_lookup_work() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let mut settings = with_streamers(&mut miner, &pool).await;
    miner.manual = Some(ManualSelection::new(10, None));
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert!(miner.watching.is_none());
    miner.manual = None;
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert_eq!(miner.watching, Some(20));
    let reads = miner.channel_reads.clone();
    miner.spawn(JobKind::Streamers, std::future::pending());
    settings.streamers_to_watch.remove(0);
    miner
        .app
        .change_settings(|_| Ok(settings.clone()))
        .await
        .unwrap();
    miner.publish(&settings).await.unwrap();
    assert!(miner.app.snapshot.read().await.mining.channel_id.is_none());
    miner.sync_channel_source(&settings, &pool);
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert!(miner.watching.is_none());
    assert!(!reads.is_cancelled());
    pool.close().await;
}

#[tokio::test]
async fn disabling_fallback_stops_the_saved_watch_without_resetting_drops_or_manual_selection() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    let off = settings
        .patched(&json!({"watchtime_fallback":false}))
        .unwrap();
    let directory = miner.channel_reads.clone();
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    let reads = miner.streamer_reads.clone();
    miner.spawn(JobKind::Watch, std::future::pending());
    watchtime::save(&mut miner, &intent, &pool, &off).await;
    finish_job(&mut miner, &pool).await;
    assert!(reads.is_cancelled());
    assert!(miner.streamers.is_empty() && miner.refresh_streamers.is_empty());
    assert_eq!(miner.subscription_ids(), [10]);
    assert!(miner.watching.is_none());
    {
        let state = miner.app.snapshot.read().await;
        assert!(!state.mining.watchtime && state.mining.channel_id.is_none());
        assert!(!state.wanted_items.is_empty());
        assert_eq!(
            state.settings.values.streamers_to_watch,
            settings.streamers_to_watch
        );
    }

    intent.send_modify(|v| v.select(WatchTarget::Channel(10, None)));
    miner.apply_intent(&pool).await;
    intent.send_modify(|v| v.select(WatchTarget::Login("other".into(), None)));
    miner.apply_intent(&pool).await;
    let lookup = miner.lookup.clone();
    assert!(lookup.is_some());
    watchtime::save(&mut miner, &intent, &pool, &settings).await;
    assert!(miner.refresh_streamers.contains_key(&20));
    assert_eq!(miner.manual.unwrap().channel, 10);
    assert_eq!(miner.lookup, lookup);
    assert!(miner.watching.is_none());
    assert!(!directory.is_cancelled());
    pool.close().await;
}

#[tokio::test]
async fn full_directory_preserves_the_active_streamer_and_the_subscription_bound() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    let mut offline = miner.channels[0].clone();
    offline.broadcast_id = None;
    let full = (1..=MAX_CHANNELS)
        .map(|id| {
            let mut channel = offline.clone();
            channel.identity.id = 1000 + id as u64;
            channel
        })
        .collect();
    miner.replace_channels(full, Instant::now(), &pool);
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    let ids = miner.subscription_ids();
    assert_eq!(ids.len(), MAX_CHANNELS);
    assert_eq!(ids[0], 20);
    assert_eq!(ids.into_iter().collect::<HashSet<_>>().len(), MAX_CHANNELS);
    miner.publish(&settings).await.unwrap();
    assert!(
        miner
            .app
            .snapshot
            .read()
            .await
            .channels
            .iter()
            .any(|c| c.id == 20 && c.watching)
    );
    pool.close().await;
}

#[tokio::test]
async fn renewal_restores_manual_selection_with_or_without_fallback() {
    for watchtime_fallback in [true, false] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = Settings {
            watchtime_fallback,
            ..Settings::default()
        };
        miner.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(60))));
        miner.manual_pending = Some("first".into());
        let saved = miner.resume();
        miner.mode = MiningMode::Watchtime;
        miner.channels.clear();
        miner.restore(&saved);
        miner.sync_channel_source(&settings, &pool);
        assert_eq!(miner.manual, saved.manual);
        assert_eq!(miner.lookup, saved.lookup);
        assert!(miner.refresh_channels.contains_key(&10));
        pool.close().await;
    }
}

#[tokio::test]
async fn saved_stream_going_live_after_empty_discovery_returns_to_verified_drops() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        match query["operationName"].as_str().unwrap() {
            "VideoPlayerStreamInfoOverlayChannel" => json!({"data":{"user":{
                "id":"10","stream":{"id":"new"},
                "broadcastSettings":{"game":{"id":"1","name":"Rust"}}
            }}}),
            "DirectoryPage_Game" => json!({"data":{"game":{"streams":{"edges":[{"node":{
                "id":"new","broadcaster":{"id":"10","login":"streamer"}
            }}]}}}}),
            other => panic!("unexpected query {other}"),
        }
    })
    .await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.event(Event::Offline(10)).await.unwrap();
    miner.channels_dirty = false;
    miner.replace_channels(vec![], Instant::now(), &pool);
    miner.reselect(&settings).await;
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    assert_eq!(miner.watching, Some(20));

    miner.event(Event::StreamUp(10)).await.unwrap();
    miner.refresh_streamers.insert(10, Instant::now());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Streamers));
    assert!(!miner.busy.contains(&JobKind::Channels));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    // StreamInfo alone cannot prove that the new broadcast has Drops.
    assert_eq!(miner.watching, Some(20));
    assert!(miner.watch_source == Source::Streamers);
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Channels));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    assert!(miner.watch_source == Source::Drops);
    assert!(miner.active_drop(&settings, Utc::now()).is_some());
    pool.close().await;
}

#[tokio::test]
async fn stale_directory_login_cannot_block_saved_stream_rediscovery() {
    for (login, rediscover) in [("oldlogin", true), ("StReAmEr", false)] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        let mut live = miner.streamers[1].clone();
        live.game = miner.channels[0].game.clone();
        miner.channels[0].identity.login = login.into();
        miner.event(Event::Offline(10)).await.unwrap();
        miner.event(Event::StreamUp(10)).await.unwrap();
        miner.channels_dirty = false;
        let at = miner.refresh_streamers[&10];
        miner.update_channels(vec![live], at, Source::Streamers, &settings);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));
        assert_eq!(miner.channels_dirty, rediscover, "login={login}");
        pool.close().await;
    }
}

#[tokio::test]
async fn saved_category_changes_only_rediscover_new_drops_candidates() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    let mut other = miner.campaigns[0].game.clone();
    other.id = 2;
    other.name = "Other".into();
    let rust = miner.campaigns[0].game.clone();
    for (game, expected) in [(other, false), (rust.clone(), true), (rust, false)] {
        miner.channels_dirty = false;
        let mut channel = miner.streamers[0].clone();
        channel.game = Some(game);
        let now = Instant::now();
        miner.refresh_streamers.insert(20, now);
        miner.update_channels(vec![channel], now, Source::Streamers, &settings);
        assert_eq!(miner.channels_dirty, expected);
    }
    // A broadcast settings event can be a title edit with no category change.
    let same = miner.streamers[0].clone();
    miner.event(Event::Changed(20)).await.unwrap();
    let due = miner.refresh_streamers[&20];
    miner.update_channels(vec![same], due, Source::Streamers, &settings);
    assert!(!miner.channels_dirty);
    pool.close().await;
}

#[tokio::test]
async fn discovery_can_preempt_fallback_while_a_streamer_batch_is_stalled() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        assert_eq!(query["operationName"], "DirectoryPage_Game");
        json!({"data":{"game":{"streams":{"edges":[{"node":{
            "id":"live","broadcaster":{"id":"30","login":"third","displayName":"Third"}
        }}]}}}})
    })
    .await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.replace_channels(vec![], Instant::now(), &pool);
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.spawn(JobKind::Streamers, std::future::pending());
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.channels_dirty = true;
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Channels));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(30));
    assert!(miner.watch_source == Source::Drops);
    miner.streamer_reads.cancel();
    finish_job(&mut miner, &pool).await;
    pool.close().await;
}

#[tokio::test]
async fn role_change_accepts_a_delayed_beacon_only_for_the_same_broadcast() {
    for replacement in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        miner.event(Event::Offline(20)).await.unwrap();
        let pending = miner.channels[0].clone();
        let requested_at = Instant::now();
        miner.watch_failures = 2;
        miner.next_watch = requested_at + WATCH_INTERVAL;
        let playback = CancellationToken::new();
        miner.playback_cancel = Some(playback.clone());
        if replacement {
            miner.streamers[1].broadcast_id = Some("replacement".into());
            miner.spawn(JobKind::Watch, std::future::pending());
        }
        miner.channels[0].drops_enabled = false;
        miner.reselect(&settings).await;
        assert!(miner.watch_source == Source::Streamers);
        assert_eq!(playback.is_cancelled(), replacement);
        if replacement {
            finish_job(&mut miner, &pool).await;
            assert_eq!(miner.watch_failures, 0);
            assert!(miner.next_watch <= Instant::now());
        } else {
            assert_eq!(miner.watch_failures, 2);
        }
        let at = requested_at + WATCH_INTERVAL + Duration::from_secs(5);
        miner
            .complete(
                Job::Watch {
                    channel: Box::new(pending),
                    result: Ok(true),
                    requested_at,
                    at,
                },
                &pool,
            )
            .await
            .unwrap();
        if replacement {
            assert!(miner.next_watch <= Instant::now());
        } else {
            assert_eq!(miner.next_watch, at + WATCH_INTERVAL);
            assert_eq!(miner.watch_failures, 0);
        }
        assert!(miner.poll_at.is_none());
        pool.close().await;
    }
}

#[tokio::test]
async fn last_streamer_going_offline_clears_the_watching_status() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert!(miner.app.snapshot.read().await.status.contains("First"));
    miner.event(Event::Offline(20)).await.unwrap();
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    let state = miner.app.snapshot.read().await;
    assert_eq!(state.mining.state, MiningState::WaitingChannel);
    assert_eq!(state.status, message("status.watchtime_waiting", &[]));
    drop(state);
    pool.close().await;
}

#[tokio::test]
async fn manual_lookup_keeps_the_acknowledgement_of_the_same_fallback_broadcast() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    let watching = miner.watch_channel(&settings).unwrap().clone();
    let requested_at = Instant::now();
    assert!(
        miner
            .finish_manual(Ok(Some(watching.clone())), Instant::now(), None)
            .is_none()
    );
    miner.reselect(&settings).await;
    let at = requested_at + WATCH_INTERVAL;
    miner
        .complete(
            Job::Watch {
                channel: Box::new(watching),
                result: Ok(true),
                requested_at,
                at,
            },
            &pool,
        )
        .await
        .unwrap();
    assert_eq!(miner.next_watch, at + WATCH_INTERVAL);
    assert!(miner.poll_at.is_none());
    pool.close().await;
}

#[tokio::test]
async fn saved_game_alone_cannot_start_special_drops_without_an_allowlist() {
    for (id, name) in [(509663, "Special Events"), (509672, "IRL")] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let mut settings = with_streamers(&mut miner, &pool).await;
        settings.games_to_watch = vec![name.into()];
        let campaign = &mut miner.campaigns[0];
        campaign.game.id = id;
        campaign.game.name = name.into();
        campaign.allowed_channels.clear();
        let mut saved = miner.streamers[1].clone();
        saved.game = Some(campaign.game.clone());
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));

        let now = Instant::now();
        miner.refresh_streamers.insert(10, now);
        miner.update_channels(vec![saved], now, Source::Streamers, &settings);
        miner.reselect(&settings).await;
        assert!(miner.refresh_channels.contains_key(&10));
        assert_eq!(miner.watching, Some(20));
        assert!(miner.active_drop(&settings, Utc::now()).is_none());

        let mut verified = miner.channels[0].clone();
        verified.drops_enabled = true;
        miner.update_channels(vec![verified], Instant::now(), Source::Drops, &settings);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert!(miner.active_drop(&settings, Utc::now()).is_some());
        pool.close().await;
    }
}
