use super::*;
use crate::dto::MiningState;

fn priorities() -> Settings {
    Settings::default()
        .patched(&json!({
            "mining_mode":"watchtime", "games_to_watch":["Rust"],
            "streamers_to_watch":[
                {"id":20,"login":"first","name":"First"},
                {"id":10,"login":"streamer","name":"Streamer"}
            ]
        }))
        .unwrap()
}

pub(super) async fn save(
    miner: &mut Mining,
    intent: &watch::Sender<Intent>,
    pool: &PubSub,
    settings: &Settings,
) {
    miner
        .app
        .change_settings(|_| Ok(settings.clone()))
        .await
        .unwrap();
    intent.send_modify(|intent| intent.settings += 1);
    miner.apply_intent(pool).await;
    miner.reselect(settings).await;
    miner.publish(settings).await.unwrap();
}

fn live_stream(query: &serde_json::Value) -> serde_json::Value {
    assert_eq!(
        query["operationName"],
        "VideoPlayerStreamInfoOverlayChannel"
    );
    let id = if query["variables"]["channel"] == "first" {
        "20"
    } else {
        "10"
    };
    json!({"data":{"user":{"id":id,"stream":{"id":format!("stream{id}")}}}})
}

#[tokio::test]
async fn watchtime_reorders_preempts_and_waits_without_falling_back_to_games() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let drops = select(&mut miner).await;
    miner.publish(&drops).await.unwrap();
    assert!(miner.app.snapshot.read().await.current_drop.is_some());

    let mut settings = priorities()
        .patched(&json!({
            "mining_priority_mode":"smart",
            "reward_target":{"campaign_id":"one","drop_id":"drop-one"}
        }))
        .unwrap();
    save(&mut miner, &intent, &pool, &settings).await;
    assert!(miner.watching.is_none());
    assert!(miner.app.snapshot.read().await.channels.is_empty());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Streamers));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.mining.state, MiningState::Watching);
        assert_eq!(state.mining.channel_id, Some(20));
        assert!(state.current_drop.is_none() && state.wanted_items.is_empty());
        assert_eq!(state.channels.iter().filter(|c| c.watching).count(), 1);
        assert!(
            state
                .channels
                .iter()
                .all(|c| !c.drops_enabled && c.game.is_none())
        );
    }
    let previous = CancellationToken::new();
    miner.playback_cancel = Some(previous.clone());
    // A saved Smart priority must not delay a Watchtime switch.
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    settings.streamers_to_watch.reverse();
    save(&mut miner, &intent, &pool, &settings).await;
    assert!(previous.is_cancelled());
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 10);
    assert!(miner.next_watch <= Instant::now());
    assert!(miner.refresh_streamers.is_empty());

    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.event(Event::StreamUp(10)).await.unwrap();
    miner.refresh_streamers.insert(10, Instant::now());
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    assert!(miner.next_watch <= Instant::now());

    settings.streamers_to_watch.remove(0);
    save(&mut miner, &intent, &pool, &settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.event(Event::Offline(20)).await.unwrap();
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert!(miner.watching.is_none());
    assert_eq!(
        miner.app.snapshot.read().await.mining.state,
        MiningState::WaitingChannel
    );
    settings.streamers_to_watch.clear();
    save(&mut miner, &intent, &pool, &settings).await;
    assert_eq!(
        miner.app.snapshot.read().await.mining.state,
        MiningState::NoSelection
    );
    assert!(miner.streamers.is_empty());
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn inventory_publication_cannot_restore_a_removed_streamer_before_channel_sync() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert_eq!(miner.app.snapshot.read().await.mining.channel_id, Some(20));

    // Inventory can finish with the new settings before the worker gets the edit.
    let (sequence, _) = miner.app.begin_inventory_refresh().await;
    settings.streamers_to_watch.remove(0);
    miner
        .app
        .change_settings(|_| Ok(settings.clone()))
        .await
        .unwrap();
    miner
        .publish_snapshot(&settings, Some(sequence))
        .await
        .unwrap();
    {
        let state = miner.app.snapshot.read().await;
        assert_eq!(state.inventory_refresh.state, RefreshState::Refreshed);
        assert!(state.mining.channel_id.is_none());
        assert!(state.channels.iter().all(|c| c.id != 20));
    }
    miner.apply_intent(&pool).await;
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert_eq!(miner.app.snapshot.read().await.mining.channel_id, Some(10));
    pool.close().await;
}

#[tokio::test]
async fn accepted_drop_claim_finishes_after_switching_to_watchtime() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        if query["operationName"] == "DropsPage_ClaimDropRewards" {
            return json!({"data":{"claimDropRewards":{"status":"ELIGIBLE_FOR_ALL"}}});
        }
        live_stream(query)
    })
    .await;
    let (dir, mut miner, intent, mut pool) = miner(&server).await;
    let drops = select(&mut miner).await;
    miner.campaigns[0].drops[0].claim_id = Some("earned-instance".into());
    miner.schedule(&drops).await;
    assert!(miner.busy.contains(&JobKind::Claim));

    let settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    finish_job(&mut miner, &pool).await;
    assert!(miner.campaigns[0].drops[0].claimed);
    assert_eq!(History::load(dir.path()).total(), 1);
    assert!(miner.journal.lock().await.pending(42).is_empty());

    miner.reselect(&settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 20);
    assert!(miner.claim_wait.is_none() && miner.poll_at.is_none());
    pool.close().await;
}

#[tokio::test]
async fn watchtime_reuses_beacons_without_polling_or_estimating_drops_and_respects_pause() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    Mock::given(method("POST"))
        .and(path("/watch"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.claim_wait = Some(("prior-reward".into(), Instant::now(), 0));
    miner.reselect(&settings).await;
    miner.streamers[0].beacon_url = Some(format!("{}/watch", server.uri()).parse().unwrap());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    finish_job(&mut miner, &pool).await;
    assert!(miner.next_watch > Instant::now());
    assert!(miner.poll_at.is_none() && miner.claim_wait.is_none());
    miner.apply_poll(
        20,
        Instant::now(),
        Some(&("drop-one".into(), 42)),
        &settings,
        Instant::now(),
    );
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
    assert_eq!(miner.campaigns[0].drops[0].estimated_minutes, 0);
    miner
        .event(Event::Progress {
            id: "drop-one".into(),
            minutes: 13,
        })
        .await
        .unwrap();
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 13);
    settings.mining_paused = true;
    save(&mut miner, &intent, &pool, &settings).await;
    assert!(miner.watch_channel(&settings).is_none());
    assert_eq!(
        miner.app.snapshot.read().await.mining.state,
        MiningState::Paused
    );
    miner.schedule_playback(&settings);
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
    settings.mining_paused = false;
    save(&mut miner, &intent, &pool, &settings).await;
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 20);
    assert!(miner.app.snapshot.read().await.current_drop.is_none());
    pool.close().await;
}

#[tokio::test]
async fn incomplete_streamer_batches_retry_only_missing_rows_without_stalling_the_worker() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        let login = query["variables"]["channel"].as_str().unwrap();
        if login == "user1" {
            return json!({"data":{"user":null},"errors":[{"message":"server error","path":["user"]}]});
        }
        json!({"data":{"user":{"id":&login[4..],"stream":{"id":"live"}}}})
    }).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut settings = priorities();
    settings.streamers_to_watch = (1..=21)
        .map(|id| ChannelIdentity {
            id,
            login: format!("user{id}"),
            name: format!("User{id}"),
        })
        .collect();
    save(&mut miner, &intent, &pool, &settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(2));
    assert_eq!(miner.refresh_streamers.len(), 2);
    assert!(miner.refresh_streamers[&1] > Instant::now());
    assert!(miner.next_retry <= Instant::now());
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.publish(&settings).await.unwrap();
    let state = miner.app.snapshot.read().await;
    assert_eq!(state.channels.len(), 20);
    assert!(state.channels.iter().all(|c| c.online && c.id != 1));
    let warning = state
        .activity
        .iter()
        .find(|event| {
            event
                .args
                .get("operation")
                .is_some_and(|op| op == "streamers")
        })
        .unwrap();
    assert!(!warning.recovered);
    let warning_id = warning.id;
    drop(state);
    assert_eq!(miner.refresh_streamers.len(), 1);
    miner.refresh_streamers.insert(1, Instant::now());
    miner
        .complete(
            Job::Streamers {
                ids: vec![1],
                result: Ok(vec![miner.streamers[0].clone()]),
                requested_at: Instant::now(),
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.refresh_streamers.is_empty());
    assert!(
        miner
            .app
            .snapshot
            .read()
            .await
            .activity
            .iter()
            .any(|event| event.id == warning_id && event.recovered)
    );
    pool.close().await;
}

#[tokio::test]
async fn switching_modes_discards_late_directory_manual_and_streamer_results() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let drops = select(&mut miner).await;
    let old = miner.channels[0].clone();
    let directory = vec![old.clone()];
    let requested_at = Instant::now();
    miner.spawn(JobKind::Channels, async move {
        Job::Channels {
            result: Ok(directory),
            requested_at,
        }
    });
    miner.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(60))));
    intent.send_modify(|intent| intent.select(WatchTarget::Login("streamer".into(), None)));
    miner.apply_intent(&pool).await;
    let revision = miner.seen.manual_revision;
    assert!(miner.manual_pending.is_some());
    let saved = priorities();
    save(&mut miner, &intent, &pool, &saved).await;
    finish_job(&mut miner, &pool).await;
    miner
        .complete_lookup(revision, requested_at, Ok(Some(old.clone())), &pool)
        .unwrap();
    assert!(miner.manual.is_none() && miner.manual_pending.is_none() && miner.lookup.is_none());
    assert_eq!(miner.streamers.len(), 2);
    assert!(miner.streamers.iter().all(|c| !c.online()));
    miner.spawn(JobKind::Streamers, async move {
        Job::Streamers {
            ids: vec![10],
            requested_at,
            result: Ok(vec![old]),
        }
    });
    let mut back = saved;
    back.mining_mode = MiningMode::Drops;
    save(&mut miner, &intent, &pool, &back).await;
    finish_job(&mut miner, &pool).await;
    assert_eq!(back.games_to_watch, drops.games_to_watch);
    assert!(miner.channels.is_empty() && miner.channels_dirty);
    assert!(miner.manual.is_none() && miner.watching.is_none());
    assert!(miner.app.snapshot.read().await.current_drop.is_none());
    pool.close().await;
}

#[tokio::test]
async fn metadata_changes_keep_the_top_live_broadcast_even_when_refresh_fails() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    let started = miner.watch_started;
    miner.streamers[0].beacon_url = Some(format!("{}/watch", server.uri()).parse().unwrap());
    miner.event(Event::Changed(20)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    assert!(miner.refresh_streamers.contains_key(&20));
    miner
        .complete(
            Job::Streamers {
                ids: vec![20],
                requested_at: Instant::now(),
                result: Err(TwitchError::Network),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watch_started, started);
    assert!(miner.watch_channel(&settings).unwrap().beacon_url.is_some());
    miner.event(Event::Offline(20)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    pool.close().await;
}

#[tokio::test]
async fn missed_stream_down_is_reconciled_without_successful_inventory_or_beacon_failures() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        if query["variables"]["channel"] == "first" {
            return json!({"data":{"user":{"id":"20","stream":null}}});
        }
        live_stream(query)
    })
    .await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut settings = priorities();
    settings.minimum_refresh_interval_minutes = 1440;
    save(&mut miner, &intent, &pool, &settings).await;
    for channel in &mut miner.streamers {
        channel.broadcast_id = Some("old".into());
    }
    miner.refresh_streamers.clear();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner
        .complete(
            Job::Inventory {
                result: Err(TwitchError::Network),
                refresh_sequence: 1,
                requested_at: Utc::now(),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.next_streamer_check = Instant::now();
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Streamers));
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    assert!(miner.next_streamer_check > Instant::now());
    assert!(miner.refresh_streamers.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn slow_failed_batches_do_not_starve_lower_priorities() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        if query["variables"]["channel"] != "user41" {
            return json!({"errors":[{"message":"resolver failed"}]});
        }
        json!({"data":{"user":{"id":"41","stream":{"id":"live"}}}})
    })
    .await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let mut settings = priorities();
    settings.streamers_to_watch = (1..=41)
        .map(|id| ChannelIdentity {
            id,
            login: format!("user{id}"),
            name: format!("User{id}"),
        })
        .collect();
    save(&mut miner, &intent, &pool, &settings).await;
    // Both failed batches have become due again while the last row waited.
    let now = Instant::now();
    for (&id, due) in &mut miner.refresh_streamers {
        *due = now
            - Duration::from_secs(if id <= 20 {
                20
            } else if id <= 40 {
                10
            } else {
                40
            });
    }
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(41));
    pool.close().await;
}

#[tokio::test]
async fn switching_modes_cancels_stalled_drops_reads_and_releases_the_watch_slot() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    select(&mut miner).await;
    for kind in [
        JobKind::Manual,
        JobKind::Update,
        JobKind::Poll,
        JobKind::Channels,
    ] {
        miner.spawn(kind, std::future::pending());
    }
    let settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    while !miner.jobs.is_empty() {
        finish_job(&mut miner, &pool).await;
    }
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    miner.cancel_watch();
    finish_job(&mut miner, &pool).await;
    pool.close().await;
}

#[tokio::test]
async fn replacement_broadcast_cancels_the_old_beacon_and_resets_its_failures() {
    let server = MockServer::start().await;
    gql_mock(&server, live_stream).await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    let previous = miner.watch_channel(&settings).unwrap().clone();
    let started = Instant::now();
    miner.spawn(JobKind::Watch, std::future::pending());
    miner.watch_failures = 2;
    miner.next_watch = started + WATCH_INTERVAL;
    let mut replacement = previous.clone();
    replacement.broadcast_id = Some("restarted".into());
    miner.refresh_streamers.insert(20, Instant::now());
    miner.update_channels(
        vec![replacement],
        Instant::now(),
        Source::Streamers,
        &settings,
    );
    miner.reselect(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert!(!miner.accept_beacon(previous, started, Instant::now()));
    assert_eq!(miner.watching, Some(20));
    assert_eq!(miner.watch_failures, 0);
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Watch));
    miner.cancel_watch();
    finish_job(&mut miner, &pool).await;
    pool.close().await;
}

#[tokio::test]
async fn saving_during_publication_prevents_old_watch_and_playback_requests() {
    for pause in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
        let settings = select(&mut miner).await;
        miner.publish = true;
        let app = miner.app.clone();
        let archive = app.archive.lock().await;
        let mut next = priorities();
        if pause {
            next = settings.clone();
            next.mining_paused = true;
        }
        {
            let publish = miner.publish_and_schedule(&settings);
            tokio::pin!(publish);
            // Poll through the archive dispatch before completing the save.
            tokio::select! {
                biased;
                result = &mut publish => panic!("archive was locked: {result:?}"),
                _ = tokio::task::yield_now() => {}
            }
            app.change_settings(|_| Ok(next)).await.unwrap();
            drop(archive);
            publish.await.unwrap();
        }
        assert!(miner.jobs.is_empty());
        pool.close().await;
    }
}

#[tokio::test]
async fn queued_mode_round_trip_supersedes_manual_watches_and_lookups_across_renewal() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let directory = tempfile::tempdir().unwrap();
    let (app, mut commands) = App::open(directory.path().into()).unwrap();
    miner.app = app.clone();
    let drops = select(&mut miner).await;
    app.change_settings(|_| Ok(drops.clone())).await.unwrap();
    intent.send_modify(|v| v.select(WatchTarget::Channel(10, None)));
    miner.apply_intent(&pool).await;
    intent.send_modify(|v| v.select(WatchTarget::Login("other".into(), None)));
    miner.apply_intent(&pool).await;
    let saved = miner.resume();
    assert!(saved.manual.is_some() && saved.lookup.is_some());
    let channel = miner.channels[0].clone();

    // Hold both notifications until both disk writes finish, as can happen
    // while the supervisor drains an old network generation.
    let before = app.snapshot.read().await.clone();
    let mut queued = vec![];
    for mode in ["watchtime", "drops"] {
        let app = app.clone();
        let write = tokio::spawn(async move {
            app.update_settings(json!({"mining_mode":mode}))
                .await
                .unwrap()
        });
        let request = tokio::time::timeout(Duration::from_secs(5), commands.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(request.command, Command::SettingsChanged));
        queued.push((request, write));
    }
    let current = app.settings.read().await.clone();
    assert_eq!(current.mode_revision, 2);
    assert_eq!(
        serde_json::to_value(&current).unwrap(),
        serde_json::to_value(&drops).unwrap()
    );
    miner.publish = true;
    miner.publish_and_schedule(&drops).await.unwrap();
    assert!(miner.jobs.is_empty());
    assert!(!app.snapshot.read().await.manual_mode.active);

    let mut previous = 0;
    for (request, write) in queued {
        intent.send_modify(|v| v.settings += 1);
        request.complete.send(Ok(())).unwrap();
        let update = write.await.unwrap();
        assert!(update.revision > previous);
        assert!(update.revision <= app.snapshot.read().await.revision);
        previous = update.revision;
    }
    let after = app.snapshot.read().await.clone();
    let patch = crate::app::projection::StatePatch::between(&before, &after);
    assert_eq!(patch.changes.mode_revision, Some(previous));
    assert_eq!(
        after.settings.values.mining_mode,
        before.settings.values.mining_mode
    );
    for renew in [false, true] {
        if renew {
            miner.restore(&saved);
        }
        miner.apply_intent(&pool).await;
        miner.reselect(&current).await;
        miner
            .complete_lookup(
                saved.seen.manual_revision,
                Instant::now(),
                Ok(Some(channel.clone())),
                &pool,
            )
            .unwrap();
        assert!(miner.manual.is_none() && miner.manual_pending.is_none() && miner.lookup.is_none());
        assert!(miner.watching.is_none() && miner.channels.is_empty());
    }
    // The old directory job can finish after a genuinely new manual selection
    // arrives, before the worker has processed the intervening settings saves.
    miner.restore(&saved);
    let requested_at = Instant::now();
    intent.send_modify(|v| {
        v.mode_revision = current.mode_revision;
        v.select(WatchTarget::Login("fresh".into(), None));
    });
    miner.replace_channels(vec![channel], requested_at, &pool);
    assert_eq!(miner.seen.manual_revision, saved.seen.manual_revision);
    miner.apply_intent(&pool).await;
    assert_eq!(miner.manual_pending.as_deref(), Some("fresh"));
    pool.close().await;
}
