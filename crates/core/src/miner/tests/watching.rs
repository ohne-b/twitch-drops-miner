use super::*;

#[tokio::test]
async fn countdown_only_runs_for_known_eligible_automatic_progress() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let id = miner.campaigns[0].drops[0].id.clone();
    miner.confirm(&id, 13, &settings);
    miner.publish(&settings).await.unwrap();
    assert!(
        miner
            .app
            .snapshot
            .read()
            .await
            .current_drop
            .as_ref()
            .unwrap()
            .countdown_running
    );
    let campaign = miner.campaigns[0].clone();
    for case in 0..7 {
        miner.campaigns[0] = campaign.clone();
        let drop = &mut miner.campaigns[0].drops[0];
        match case {
            0 => drop.progress_disputed = true,
            1 => drop.confirmed_at = None,
            2 => drop.confirmed_minutes = drop.required_minutes,
            3 => drop.estimated_minutes = MAX_ESTIMATED_MINUTES,
            4 => drop.prerequisites.push("unclaimed".into()),
            5 => miner.manual = Some(ManualSelection::new(10, None)),
            _ => {
                miner.manual = None;
                miner.channels[0].broadcast_id = None;
            }
        }
        miner.publish(&settings).await.unwrap();
        assert!(
            !miner
                .app
                .snapshot
                .read()
                .await
                .current_drop
                .as_ref()
                .is_some_and(|progress| progress.countdown_running),
            "case {case}"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn quick_resume_waits_for_a_matching_worker_publication() {
    use crate::{app::projection::StatePatch, dto::MiningState};

    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let original = select(&mut miner).await;
    let app = miner.app.clone();
    app.snapshot.write().await.login.user_id = Some(42);
    app.change_settings(|_| Ok(original.clone())).await.unwrap();
    let id = miner.campaigns[0].drops[0].id.clone();
    miner.confirm(&id, 13, &original);
    miner.publish(&original).await.unwrap();
    let before = app.snapshot.read().await.clone();
    assert_eq!(before.mining.state, MiningState::Watching);

    // Both durable writes can publish before the worker sees either command.
    for paused in [true, false] {
        let update = app
            .change_settings(|current| {
                Ok(current
                    .values
                    .patched(&json!({"mining_paused":paused}))
                    .unwrap())
            })
            .await
            .unwrap();
        let state = app.snapshot.read().await;
        assert_eq!(state.revision, update.revision);
        assert_eq!(state.settings.values.mining_paused, paused);
    }
    let current = app.settings.read().await.clone();
    let pending = app.snapshot.read().await.clone();
    assert_eq!(pending.mining.state, MiningState::Paused);
    let patch = StatePatch::between(&before, &pending);
    assert_eq!(patch.changes.mining.unwrap().state, MiningState::Paused);
    assert_eq!(pending.current_drop, before.current_drop);

    // Neither an old projection nor inventory reading the new settings before
    // reselection can confirm a resumed watch.
    miner.publish(&original).await.unwrap();
    assert_eq!(app.snapshot.read().await.mining.state, MiningState::Paused);
    miner.publish(&current).await.unwrap();
    assert_eq!(app.snapshot.read().await.mining.state, MiningState::Paused);
    miner.publish = false;
    miner.reselect(&current).await;
    assert!(miner.publish);
    miner.publish(&current).await.unwrap();
    let resumed = app.snapshot.read().await;
    assert_eq!(resumed.mining.state, MiningState::Watching);
    assert!(resumed.current_drop.as_ref().unwrap().countdown_running);
    drop(resumed);
    pool.close().await;
}

#[tokio::test]
async fn coalesced_pause_and_resume_fence_old_watch_work_before_reselection() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let original = select(&mut miner).await;
    let id = miner.campaigns[0].drops[0].id.clone();
    miner.confirm(&id, 13, &original);
    let requested_at = Instant::now();
    let paused = original.patched(&json!({"mining_paused":true})).unwrap();
    let resumed = paused.patched(&json!({"mining_paused":false})).unwrap();
    *miner.app.settings.write().await = resumed.clone();

    // Completion can win the worker select before its settings notification.
    miner
        .complete(
            Job::Watch {
                channel: Box::new(miner.channels[0].clone()),
                result: Ok(true),
                requested_at,
                at: Instant::now(),
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.poll_at.is_none());
    miner.apply_poll(10, requested_at, Some(&(id, 29)), &resumed, Instant::now());
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 13);
    miner.publish = true;
    miner.publish_and_schedule(&original).await.unwrap();
    assert!(miner.jobs.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn pause_stops_automatic_and_manual_watches_and_fences_late_results() {
    for manual in [false, true] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/track"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let (_dir, mut miner, intent, mut pool) = miner(&server).await;
        let mut settings = select(&mut miner).await;
        miner.channels[0].beacon_url = Some(format!("{}/track", server.uri()).parse().unwrap());
        if manual {
            miner.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(300))));
        }
        let selection = miner.manual;
        let id = miner.campaigns[0].drops[0].id.clone();
        miner.confirm(&id, 13, &settings);
        miner.publish(&settings).await.unwrap();
        let mut progress = miner.app.snapshot.read().await.current_drop.clone();
        assert!(progress.is_some());
        assert_eq!(progress.as_ref().unwrap().countdown_running, !manual);
        progress.as_mut().unwrap().countdown_running = false;
        let requested_at = Instant::now();
        let channel = miner.channels[0].clone();
        miner.spawn(JobKind::Watch, std::future::pending());
        settings.mining_paused = true;
        *miner.app.settings.write().await = settings.clone();
        miner.reselect(&settings).await;
        assert!(
            miner
                .jobs
                .join_next()
                .await
                .unwrap()
                .err()
                .unwrap()
                .is_cancelled()
        );
        miner.busy.remove(&JobKind::Watch);
        miner.watch_abort = None;
        miner.publish(&settings).await.unwrap();
        {
            let state = miner.app.snapshot.read().await;
            assert_eq!(state.mining.state, crate::dto::MiningState::Paused);
            assert_eq!(state.current_drop, progress);
            assert!(state.channels.iter().all(|c| !c.watching));
        }
        miner.poll_at = Some(Instant::now());
        miner.schedule(&settings).await;
        assert!(miner.jobs.is_empty(), "pause must block polls and beacons");
        assert_eq!(miner.manual, selection);
        let original_stream = miner.channels[0].clone();
        miner.channels[0].broadcast_id = None;
        miner.reselect(&settings).await;
        miner.publish(&settings).await.unwrap();
        assert_eq!(
            miner.app.snapshot.read().await.current_drop,
            progress,
            "a paused reward survives the stream going offline"
        );
        let original_reward = miner.campaigns[0].drops[0].clone();
        miner.campaigns[0].drops[0].confirm(14, Utc::now());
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
            14
        );
        miner.campaigns[0].drops[0] = original_reward;
        miner.channels[0] = original_stream;
        settings.mining_paused = false;
        *miner.app.settings.write().await = settings.clone();
        miner.reselect(&settings).await;
        miner
            .complete(
                Job::Watch {
                    channel: Box::new(channel),
                    result: Ok(true),
                    requested_at,
                    at: Instant::now(),
                },
                &pool,
            )
            .await
            .unwrap();
        miner
            .complete(
                Job::Poll {
                    channel: 10,
                    result: Ok(Some((id, 29))),
                    requested_at,
                },
                &pool,
            )
            .await
            .unwrap();
        assert!(
            miner.poll_at.is_none(),
            "old watch cannot restore a polling deadline"
        );
        assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 13);
        miner.schedule(&settings).await;
        assert!(miner.busy.contains(&JobKind::Watch));
        finish_job(&mut miner, &pool).await;
        assert_eq!(miner.manual, selection);
        settings.mining_paused = true;
        miner.reselect(&settings).await;
        intent.send_modify(|intent| intent.clear += 1);
        miner.apply_intent(&pool).await;
        miner.publish(&settings).await.unwrap();
        assert!(
            miner.app.snapshot.read().await.current_drop.is_none(),
            "cache clear must discard the retained paused reward"
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn paused_mining_keeps_inventory_and_earned_claims_running() {
    let server = MockServer::start().await;
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "Inventory" => json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[],"gameEventDrops":[]}}}}),
        "DropsPage_ClaimDropRewards" => json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}}),
        _ => panic!("unexpected mining operation while paused"),
    }).await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = Settings {
        mining_paused: true,
        ..Settings::default()
    };
    *miner.app.settings.write().await = settings.clone();
    miner.reselect(&settings).await;
    miner.campaigns[0].drops[0].claim_id = Some("earned-instance".into());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Claim));
    finish_job(&mut miner, &pool).await;
    assert_eq!(History::load(dir.path()).total(), 1);
    miner.refresh = true;
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Inventory));
    finish_job(&mut miner, &pool).await;
    assert_eq!(
        miner.app.snapshot.read().await.mining.state,
        crate::dto::MiningState::Paused
    );
    pool.close().await;
}

#[tokio::test]
async fn notification_failures_preserve_retry_deadlines_and_due_manual_or_automatic_watches() {
    for manual in [false, true] {
        for backing_off in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/beacon"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            let (_dir, mut mining, _intent, mut pool) = miner(&server).await;
            let settings = select(&mut mining).await;
            if manual {
                mining.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(60))));
            }
            let selection = mining.manual;
            mining.channels[0].beacon_url =
                Some(format!("{}/beacon", server.uri()).parse().unwrap());
            mining.next_watch = Instant::now();
            let watch_due = mining.next_watch;
            if backing_off {
                mining.next_retry = Instant::now() + Duration::from_secs(30);
            }
            let retry_due = mining.next_retry;
            let console_count = mining.app.snapshot.read().await.console.len();
            mining
                .complete(Job::Notification(Err(TwitchError::Status(500))), &pool)
                .await
                .unwrap();
            assert_eq!(mining.next_retry, retry_due);
            assert_eq!(mining.next_watch, watch_due);
            assert_eq!(mining.manual, selection);
            assert_eq!(mining.watching, Some(10));
            assert_eq!(
                mining.app.snapshot.read().await.console.len(),
                console_count + 1
            );
            if !backing_off {
                assert!(mining.next_retry <= Instant::now());
                mining.schedule(&settings).await;
                assert!(mining.busy.contains(&JobKind::Watch));
                finish_job(&mut mining, &pool).await;
            }
            pool.close().await;
        }
    }
    for error in [TwitchError::Unauthorized, TwitchError::Cancelled] {
        let server = MockServer::start().await;
        let (_dir, mut mining, _intent, mut pool) = miner(&server).await;
        assert_eq!(
            mining.complete(Job::Notification(Err(error)), &pool).await,
            Err(error)
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn only_selected_games_send_beacons_and_inventory_io_does_not_block_watch_cadence() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/streamer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(r#"{{"beacon_url":"{}/track"}}"#, server.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/track"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.schedule(&Settings::default()).await;
    assert!(miner.jobs.is_empty());
    let settings = select(&mut miner).await;
    assert_eq!(miner.watching, Some(10));
    miner.busy.insert(JobKind::Inventory);
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    finish_job(&mut miner, &pool).await;
    assert!(miner.next_watch >= Instant::now() + Duration::from_secs(58));
    assert!(miner.poll_at.unwrap() >= Instant::now() + Duration::from_secs(19));
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.url.path() == "/track").count(),
        1
    );
    *miner.app.settings.write().await = Settings::default();
    miner.reselect(&Settings::default()).await;
    assert!(miner.watching.is_none());
    pool.close().await;
}

async fn server_with_expired_beacon() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/streamer"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(r#"{{"beacon_url":"{}/new-track"}}"#, server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    for (endpoint, status) in [("/old-track", 410), ("/new-track", 204)] {
        Mock::given(method("POST"))
            .and(path(endpoint))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
    }
    server
}

#[tokio::test]
async fn failed_beacon_is_rediscovered_after_switching_roles_and_back() {
    for drops_first in [false, true] {
        let server = server_with_expired_beacon().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = fallback::with_streamers(&mut miner, &pool).await;
        miner.event(Event::Offline(20)).await.unwrap();
        miner.channels[0].drops_enabled = drops_first;
        miner.reselect(&settings).await;
        let origin = miner.watch_source;
        let cached = match origin {
            Source::Drops => &mut miner.channels[0],
            Source::Streamers => &mut miner.streamers[1],
        };
        cached.beacon_url = Some(format!("{}/old-track", server.uri()).parse().unwrap());
        miner.schedule(&settings).await;
        assert!(miner.busy.contains(&JobKind::Watch));

        // The same broadcast switches roles before the failed POST completes.
        miner.channels[0].drops_enabled = !drops_first;
        miner.reselect(&settings).await;
        assert!(miner.watch_source != origin);
        finish_job(&mut miner, &pool).await;
        assert_eq!(miner.watch_failures, 1);
        miner.channels[0].drops_enabled = drops_first;
        miner.reselect(&settings).await;
        assert!(miner.watch_source == origin);
        let mut retry = miner.watch_channel(&settings).unwrap().clone();
        assert!(retry.beacon_url.is_none(), "drops_first={drops_first}");
        let requested_at = Instant::now();
        assert_eq!(
            miner.client.send_watch(&mut retry, Utc::now()).await,
            Ok(true)
        );
        assert!(miner.accept_beacon(retry, requested_at, Instant::now()));
        for row in [&miner.channels[0], &miner.streamers[1]] {
            assert_eq!(row.beacon_url.as_ref().unwrap().path(), "/new-track");
        }
        pool.close().await;
    }
}

#[tokio::test]
async fn newly_enabled_fallback_keeps_the_latest_beacon_after_delayed_discovery() {
    for acknowledged in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, intent, mut pool) = miner(&server).await;
        let mut settings = Settings {
            games_to_watch: vec!["Rust".into()],
            streamers_to_watch: vec![miner.channels[0].identity.clone()],
            watchtime_fallback: false,
            ..Settings::default()
        };
        watchtime::save(&mut miner, &intent, &pool, &settings).await;
        settings.watchtime_fallback = true;
        watchtime::save(&mut miner, &intent, &pool, &settings).await;
        assert!(!miner.streamers[0].online());

        let url: url::Url = format!("{}/track", server.uri()).parse().unwrap();
        miner.channels[0].beacon_url = (!acknowledged).then_some(url.clone());
        let started = Instant::now();
        let mut directory = miner.channels[0].clone();
        directory.drops_enabled = false;
        let mut watch = miner.channels[0].clone();
        let expected = acknowledged.then_some(url);
        watch.beacon_url = expected.clone();
        assert!(miner.accept_beacon(watch, Instant::now(), Instant::now()));

        miner.replace_channels(vec![directory], started, &pool);
        miner.reselect(&settings).await;
        assert!(miner.watch_source == Source::Streamers);
        assert_eq!(miner.channels[0].beacon_url, expected);
        assert_eq!(miner.streamers[0].beacon_url, expected);
        pool.close().await;
    }
}

#[tokio::test]
async fn discovery_reuses_a_saved_beacon_only_for_the_same_broadcast() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = fallback::with_streamers(&mut miner, &pool).await;
    miner.event(Event::Offline(20)).await.unwrap();
    let mut directory = miner.channels[0].clone();
    miner.replace_channels(vec![], Instant::now(), &pool);
    miner.reselect(&settings).await;
    assert!(miner.watch_source == Source::Streamers);
    let mut watch = miner.watch_channel(&settings).unwrap().clone();
    watch.beacon_url = Some(format!("{}/track", server.uri()).parse().unwrap());
    assert!(miner.accept_beacon(watch, Instant::now(), Instant::now()));

    miner.replace_channels(vec![directory.clone()], Instant::now(), &pool);
    miner.reselect(&settings).await;
    assert!(miner.watch_source == Source::Drops);
    assert!(miner.channels[0].beacon_url.is_some());
    directory.broadcast_id = Some("replacement".into());
    miner.replace_channels(vec![directory], Instant::now(), &pool);
    assert!(miner.channels[0].beacon_url.is_none());
    assert!(miner.streamers[1].beacon_url.is_none());
    pool.close().await;
}

#[tokio::test]
async fn beacon_updates_require_both_the_broadcaster_and_broadcast_to_match() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = fallback::with_streamers(&mut miner, &pool).await;
    let mut watch = miner.watch_channel(&settings).unwrap().clone();
    miner.streamers[0]
        .broadcast_id
        .clone_from(&watch.broadcast_id);
    miner.streamers[1].broadcast_id = Some("replacement".into());
    watch.beacon_url = Some(format!("{}/track", server.uri()).parse().unwrap());
    assert!(miner.accept_beacon(watch, Instant::now(), Instant::now()));
    assert!(miner.channels[0].beacon_url.is_some());
    assert!(miner.streamers.iter().all(|row| row.beacon_url.is_none()));
    pool.close().await;
}

#[tokio::test]
async fn failed_cached_beacon_is_rediscovered_and_late_metadata_cannot_restore_it() {
    let server = server_with_expired_beacon().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.channels[0].beacon_url = Some(format!("{}/old-track", server.uri()).parse().unwrap());
    let stale_channels = miner.channels.clone();
    let requested_at = Instant::now();
    let settings = select(&mut miner).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert!(miner.channels[0].beacon_url.is_none());
    miner
        .complete(
            Job::Update {
                result: Ok(stale_channels),
                requested_at,
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.channels[0].beacon_url.is_none());
    miner.next_watch = Instant::now();
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert_eq!(
        miner.channels[0].beacon_url.as_ref().unwrap().path(),
        "/new-track"
    );
    pool.close().await;
}

#[tokio::test]
async fn watch_cache_changes_preserve_overlapping_stream_metadata_in_both_completion_orders() {
    for discovery in [false, true] {
        for change in [
            "offline",
            "broadcast",
            "category",
            "drops-disabled",
            "unchanged",
        ] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
            select(&mut miner).await;
            miner.channels[0].beacon_url = Some(format!("{}/old", server.uri()).parse().unwrap());
            let watch_started = Instant::now();
            let mut watched = miner.channels[0].clone();
            watched.beacon_url = None;
            let metadata_started = Instant::now();
            let mut fresh = miner.channels[0].clone();
            match change {
                "offline" => fresh = Channel::offline(fresh.identity, false),
                "broadcast" => {
                    fresh.broadcast_id = Some("stream2".into());
                    fresh.beacon_url = None;
                }
                "category" => fresh.game = None,
                "drops-disabled" => fresh.drops_enabled = false,
                _ => {}
            }
            let update = if discovery {
                Job::Channels {
                    result: Ok(vec![fresh.clone()]),
                    requested_at: metadata_started,
                }
            } else {
                Job::Update {
                    result: Ok(vec![fresh.clone()]),
                    requested_at: metadata_started,
                }
            };
            let watch = Job::Watch {
                channel: Box::new(watched),
                result: Err(TwitchError::Network),
                requested_at: watch_started,
                at: Instant::now(),
            };
            if change == "unchanged" {
                // A newer unchanged refresh cannot suppress an in-flight failure.
                miner.complete(update, &pool).await.unwrap();
                miner.complete(watch, &pool).await.unwrap();
            } else {
                miner.complete(watch, &pool).await.unwrap();
                miner.complete(update, &pool).await.unwrap();
            }
            let current = &miner.channels[0];
            assert_eq!(current.broadcast_id, fresh.broadcast_id, "{change}");
            assert_eq!(current.game, fresh.game, "{change}");
            assert_eq!(current.drops_enabled, fresh.drops_enabled, "{change}");
            assert!(current.beacon_url.is_none(), "{change}");
            // Metadata edits preserve the failure. A different or ended
            // broadcast cannot carry it into the next watch.
            let same_broadcast = !matches!(change, "offline" | "broadcast");
            assert_eq!(miner.watch_failures, u8::from(same_broadcast), "{change}");
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn repeated_watch_failures_renew_connections_but_success_and_stale_results_do_not() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    select(&mut miner).await;
    for (result, count) in [
        (Err(TwitchError::Network), 1),
        (Ok(false), 2),
        (Ok(true), 0),
        (Err(TwitchError::Network), 1),
        (Err(TwitchError::Network), 2),
        (Err(TwitchError::Network), 3),
    ] {
        let completed = miner
            .complete(
                Job::Watch {
                    channel: Box::new(miner.channels[0].clone()),
                    result,
                    requested_at: Instant::now(),
                    at: Instant::now(),
                },
                &pool,
            )
            .await;
        assert_eq!(miner.watch_failures, count);
        assert_eq!(
            completed,
            if count == 3 {
                Err(TwitchError::Network)
            } else {
                Ok(())
            }
        );
    }
    miner.watch_failures = 0;
    miner.refresh_channels.clear();
    let stale = miner.channels[0].clone();
    let requested_at = Instant::now();
    miner.channels[0].beacon_url = Some(format!("{}/fresh", server.uri()).parse().unwrap());
    miner
        .beacon_events
        .insert(10, requested_at + Duration::from_nanos(1));
    for result in [Err(TwitchError::Network), Ok(true)] {
        miner
            .complete(
                Job::Watch {
                    channel: Box::new(stale.clone()),
                    result,
                    requested_at,
                    at: Instant::now(),
                },
                &pool,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        miner.channels[0].beacon_url.as_ref().unwrap().path(),
        "/fresh"
    );
    assert_eq!(miner.watch_failures, 0);
    assert!(miner.refresh_channels.is_empty());
    pool.close().await;
}
