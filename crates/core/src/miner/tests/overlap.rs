use super::{fallback::with_streamers, *};

#[tokio::test]
async fn saved_only_offline_event_fences_directory_and_manual_results() {
    for manual in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        let late = miner.channels[0].clone();
        miner.replace_channels(vec![], Instant::now(), &pool);
        miner.event(Event::Offline(20)).await.unwrap();
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert!(miner.watch_source == Source::Streamers);

        tokio::time::pause();
        let requested_at = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::time::resume();
        miner.event(Event::Offline(10)).await.unwrap();
        miner.reselect(&settings).await;
        if manual {
            assert_eq!(
                miner.finish_manual(Ok(Some(late)), requested_at, None),
                None
            );
            assert_eq!(miner.manual.unwrap().channel, 10);
        } else {
            miner.replace_channels(vec![late], requested_at, &pool);
        }
        miner.reselect(&settings).await;
        assert!(miner.watching.is_none(), "manual={manual}");
        pool.close().await;
    }
}

#[tokio::test]
async fn newest_broadcast_evidence_wins_in_both_completion_orders() {
    for directory_first in [true, false] {
        for (saved_newer, broadcast) in [
            (true, None),
            (true, Some("replacement")),
            (true, Some("stream1")),
            (false, None),
            (false, Some("replacement")),
        ] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _, mut pool) = miner(&server).await;
            let settings = with_streamers(&mut miner, &pool).await;
            if broadcast.is_some() {
                miner.event(Event::Offline(20)).await.unwrap();
            }
            let mut saved = miner.streamers[1].clone();
            saved.broadcast_id = broadcast.map(str::to_owned);
            let earlier = Instant::now();
            let later = earlier + Duration::from_millis(1);
            miner.refresh_streamers.insert(10, earlier);
            let check = Job::Streamers {
                ids: vec![10],
                requested_at: if saved_newer { later } else { earlier },
                result: Ok(vec![saved]),
            };
            let directory = Job::Channels {
                requested_at: if saved_newer { earlier } else { later },
                result: Ok(miner.channels.clone()),
            };
            let jobs = if directory_first {
                [directory, check]
            } else {
                [check, directory]
            };
            for job in jobs {
                miner.complete(job, &pool).await.unwrap();
                miner.reselect(&settings).await;
            }
            let (id, stream, source) = match (saved_newer, broadcast) {
                (true, None) => (20, "stream2", Source::Streamers),
                (true, Some("replacement")) => (10, "replacement", Source::Streamers),
                _ => (10, "stream1", Source::Drops),
            };
            let current = miner.watch_channel(&settings).unwrap();
            assert_eq!(
                (current.identity.id, current.broadcast_id.as_deref()),
                (id, Some(stream)),
                "directory_first={directory_first} saved_newer={saved_newer} broadcast={broadcast:?}"
            );
            assert!(miner.watch_source == source);
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn replacement_keeps_a_fresh_eligibility_check_after_a_late_update() {
    for saved_first in [false, true] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        miner.manual = Some(ManualSelection::new(10, None));
        let earlier = Instant::now();
        let later = earlier + Duration::from_millis(1);
        miner.refresh_channels.insert(10, earlier);
        miner.refresh_streamers.insert(10, earlier);
        let mut replacement = miner.streamers[1].clone();
        replacement.broadcast_id = Some("new-live".into());
        let update = Job::Update {
            requested_at: earlier,
            result: Ok(miner.channels.clone()),
        };
        let saved = Job::Streamers {
            ids: vec![10],
            requested_at: later,
            result: Ok(vec![replacement.clone()]),
        };
        let jobs = if saved_first {
            [saved, update]
        } else {
            [update, saved]
        };
        for job in jobs {
            miner.complete(job, &pool).await.unwrap();
            miner.reselect(&settings).await;
        }
        assert!(miner.watching.is_none());
        assert!(
            miner
                .refresh_channels
                .get(&10)
                .is_some_and(|due| *due >= later)
        );
        miner.update_channels(vec![replacement], later, Source::Drops, &settings);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert!(miner.refresh_channels.is_empty());
        pool.close().await;
    }
}

#[tokio::test]
async fn removing_a_saved_identity_preserves_newer_evidence_during_lookup() {
    for manual in [false, true] {
        for evidence in [
            "offline event",
            "offline check",
            "replacement",
            "same broadcast",
        ] {
            let server = MockServer::start().await;
            let (_dir, mut miner, intent, mut pool) = miner(&server).await;
            let mut settings = with_streamers(&mut miner, &pool).await;
            let old = miner.channels[0].clone();
            miner.replace_channels(vec![], Instant::now(), &pool);
            let requested_at = Instant::now();
            if manual {
                intent.send_modify(|v| v.select(WatchTarget::Login("streamer".into(), None)));
                let revision = intent.borrow().manual_revision;
                miner.spawn(JobKind::Manual, async move {
                    Job::Manual {
                        revision,
                        requested_at,
                        result: Box::new(Ok(Some(old))),
                    }
                });
            } else {
                miner.spawn(JobKind::Channels, async move {
                    Job::Channels {
                        requested_at,
                        result: Ok(vec![old]),
                    }
                });
            }
            if evidence == "offline event" {
                miner.event(Event::Offline(10)).await.unwrap();
            } else {
                let mut newer = miner.streamers[1].clone();
                newer.broadcast_id = match evidence {
                    "offline check" => None,
                    "replacement" => Some("replacement".into()),
                    _ => Some("stream1".into()),
                };
                miner.refresh_streamers.insert(10, requested_at);
                miner.update_channels(
                    vec![newer],
                    requested_at + Duration::from_millis(1),
                    Source::Streamers,
                    &settings,
                );
            }
            settings.streamers_to_watch.clear();
            miner.sync_channel_source(&settings, &pool);
            finish_job(&mut miner, &pool).await;
            miner.reselect(&settings).await;
            assert_eq!(miner.manual.is_some(), manual);
            assert_eq!(
                miner.watching,
                (evidence == "same broadcast").then_some(10),
                "manual={manual} evidence={evidence}"
            );
            if evidence == "replacement" {
                assert!(miner.refresh_channels.contains_key(&10), "manual={manual}");
                let mut fresh = miner.channels[0].clone();
                fresh.broadcast_id = Some("replacement".into());
                fresh.drops_enabled = true;
                fresh.game = Some(miner.campaigns[0].game.clone());
                miner.update_channels(
                    vec![fresh],
                    Instant::now() + Duration::from_secs(1),
                    Source::Drops,
                    &settings,
                );
                miner.reselect(&settings).await;
                assert_eq!(miner.watching, Some(10));
            }
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn stale_saved_login_cannot_suppress_a_renamed_live_channel() {
    for saved_first in [true, false] {
        for login in ["renamed", "StReAmEr"] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _, mut pool) = miner(&server).await;
            let settings = with_streamers(&mut miner, &pool).await;
            let mut live = miner.channels[0].clone();
            live.identity.login = login.into();
            miner.replace_channels(vec![], Instant::now(), &pool);
            let earlier = Instant::now();
            let directory = Job::Channels {
                requested_at: earlier,
                result: Ok(vec![live]),
            };
            miner.refresh_streamers.insert(10, earlier);
            let saved = Job::Streamers {
                ids: vec![10],
                requested_at: earlier + Duration::from_millis(1),
                result: Ok(vec![Channel::offline(
                    miner.streamers[1].identity.clone(),
                    false,
                )]),
            };
            let jobs = if saved_first {
                [saved, directory]
            } else {
                [directory, saved]
            };
            for job in jobs {
                miner.complete(job, &pool).await.unwrap();
                miner.reselect(&settings).await;
            }
            let expected = if login == "renamed" { 10 } else { 20 };
            assert_eq!(
                miner.watching,
                Some(expected),
                "login={login} saved_first={saved_first}"
            );
            assert!(!miner.streamers[1].online());
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn old_login_refresh_cannot_erase_a_renamed_directory_match() {
    for directory_first in [true, false] {
        for (old, new, renamed) in [
            ("oldlogin", "streamer", true),
            ("StReAmEr", "streamer", false),
            ("Unlisted", "unlisted", false),
        ] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _, mut pool) = miner(&server).await;
            let settings = with_streamers(&mut miner, &pool).await;
            let mut live = miner.channels[0].clone();
            live.broadcast_id = Some("new-live".into());
            live.identity.login = new.into();
            miner.channels[0].identity.login = old.into();
            miner.event(Event::Offline(10)).await.unwrap();
            miner.event(Event::StreamUp(10)).await.unwrap();
            miner.reselect(&settings).await;
            assert_eq!(miner.watching, Some(20));

            let directory = Job::Channels {
                requested_at: Instant::now(),
                result: Ok(vec![live]),
            };
            let update = Job::Update {
                requested_at: miner.refresh_channels[&10],
                result: Ok(miner.channels.clone()),
            };
            for job in if directory_first {
                [directory, update]
            } else {
                [update, directory]
            } {
                miner.complete(job, &pool).await.unwrap();
                miner.reselect(&settings).await;
            }
            assert_eq!(
                miner.watching,
                Some(if renamed { 10 } else { 20 }),
                "{old} -> {new}, directory_first={directory_first}"
            );
            assert_eq!(miner.watch_source == Source::Drops, renamed);
            assert_eq!(miner.active_drop(&settings, Utc::now()).is_some(), renamed);
            assert!(miner.refresh_channels.is_empty());
            pool.close().await;
        }
    }
}

#[tokio::test]
async fn obsolete_refresh_preserves_pending_work_for_the_current_login() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    let mut obsolete = Channel::offline(miner.channels[0].identity.clone(), false);
    obsolete.identity.login = "oldlogin".into();
    let started = miner.watch_started;
    let now = Instant::now();
    miner.refresh_channels.insert(10, now);
    miner.update_channels(vec![obsolete], now, Source::Drops, &settings);
    miner.reselect(&settings).await;
    assert_eq!(miner.refresh_channels.get(&10), Some(&now));
    assert_eq!(miner.watch_started, started);
    assert_eq!(miner.watching, Some(10));
    assert_eq!(miner.channels[0].identity.login, "streamer");
    pool.close().await;
}

#[tokio::test]
async fn empty_directory_cannot_erase_a_newer_stream_up_or_its_eligibility_check() {
    for directory_first in [true, false] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        let mut verified = miner.channels[0].clone();
        verified.broadcast_id = Some("new-live".into());
        miner.event(Event::Offline(10)).await.unwrap();
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));

        let directory = Job::Channels {
            requested_at: Instant::now(),
            result: Ok(vec![]),
        };
        miner.event(Event::StreamUp(10)).await.unwrap();
        let at = miner.refresh_streamers[&10];
        let mut saved = verified.clone();
        saved.drops_enabled = false;
        miner.update_channels(vec![saved], at, Source::Streamers, &settings);
        let update = Job::Update {
            requested_at: at,
            result: Ok(vec![verified]),
        };
        let jobs = if directory_first {
            [directory, update]
        } else {
            [update, directory]
        };
        for job in jobs {
            miner.complete(job, &pool).await.unwrap();
            miner.reselect(&settings).await;
        }
        assert_eq!(
            miner.watching,
            Some(10),
            "directory_first={directory_first}"
        );
        assert!(miner.watch_source == Source::Drops);
        assert!(miner.active_drop(&settings, Utc::now()).is_some());

        // A subsequent search is authoritative.
        miner.replace_channels(vec![], at + Duration::from_secs(1), &pool);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));
        pool.close().await;
    }
}

#[tokio::test]
async fn saved_game_change_fences_older_drops_metadata_on_the_same_broadcast() {
    for listed in [true, false] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        let old = miner.channels[0].clone();
        if !listed {
            miner.replace_channels(vec![], Instant::now(), &pool);
        }
        let earlier = Instant::now();
        let later = earlier + Duration::from_millis(1);
        let mut changed = miner.streamers[1].clone();
        changed.game = Some(Game::parse(&json!({"id":"2","name":"Other"})).unwrap());
        miner.refresh_streamers.insert(10, later);
        miner.update_channels(vec![changed], later, Source::Streamers, &settings);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));
        assert!(miner.active_drop(&settings, Utc::now()).is_none());

        // A later check without a game must also keep the newer category evidence.
        let mut missing = miner.streamers[1].clone();
        missing.game = None;
        let latest = later + Duration::from_millis(1);
        miner.refresh_streamers.insert(10, latest);
        miner.update_channels(vec![missing], latest, Source::Streamers, &settings);
        miner.replace_channels(vec![old.clone()], earlier, &pool);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(20));
        assert!(miner.refresh_channels.contains_key(&10));
        miner.update_channels(
            vec![old],
            later + Duration::from_secs(1),
            Source::Drops,
            &settings,
        );
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert!(miner.watch_source == Source::Drops);
        assert_eq!(miner.streamers[1].game_id(), Some(1));
        pool.close().await;
    }
}

#[tokio::test]
async fn a_saved_category_change_preserves_a_manual_watch_and_its_broadcast() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = with_streamers(&mut miner, &pool).await;
    miner.manual = Some(ManualSelection::new(10, None));
    let started = miner.watch_started;
    let mut saved = miner.streamers[1].clone();
    for game in [
        Some(Game::parse(&json!({"id":"2","name":"Other"})).unwrap()),
        None,
    ] {
        saved.game = game;
        let now = Instant::now();
        miner.refresh_streamers.insert(10, now);
        miner.update_channels(vec![saved.clone()], now, Source::Streamers, &settings);
        miner.reselect(&settings).await;
        let watched = miner.watch_channel(&settings).unwrap();
        assert_eq!(watched.identity.id, 10);
        assert_eq!(watched.game_id(), Some(2));
        assert_eq!(miner.streamers[1].game_id(), Some(2));
        assert!(!watched.drops_enabled);
        assert_eq!(miner.watch_started, started);
        assert!(miner.refresh_channels.contains_key(&10));
    }
    pool.close().await;
}

#[tokio::test]
async fn missing_direct_game_keeps_the_saved_category_without_granting_drops() {
    for saved_first in [true, false] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = with_streamers(&mut miner, &pool).await;
        miner.replace_channels(miner.channels.clone(), Instant::now(), &pool);
        miner.event(Event::Offline(20)).await.unwrap();
        miner.event(Event::Changed(10)).await.unwrap();
        miner.reselect(&settings).await;
        let earlier = miner.refresh_streamers[&10];
        let mut changed = miner.streamers[1].clone();
        changed.game = Some(Game::parse(&json!({"id":"2","name":"Other"})).unwrap());
        let mut missing = changed.clone();
        missing.game = None;
        let saved = Job::Streamers {
            ids: vec![10],
            requested_at: earlier,
            result: Ok(vec![changed]),
        };
        let direct = Job::Update {
            requested_at: earlier + Duration::from_millis(1),
            result: Ok(vec![missing]),
        };
        for job in if saved_first {
            [saved, direct]
        } else {
            [direct, saved]
        } {
            miner.complete(job, &pool).await.unwrap();
            miner.reselect(&settings).await;
        }
        assert!(miner.watch_source == Source::Streamers);
        assert_eq!(miner.watch_channel(&settings).unwrap().game_id(), Some(2));
        assert_eq!(miner.channels[0].game_id(), None);
        assert!(miner.refresh_channels.is_empty());
        miner.publish(&settings).await.unwrap();
        let state = miner.app.snapshot.read().await;
        let watched = state.channels.iter().find(|c| c.watching).unwrap();
        assert_eq!(watched.game_id, Some(2));
        assert!(state.current_drop.is_none());
        drop(state);
        pool.close().await;
    }
}

#[tokio::test]
async fn missing_saved_game_does_not_override_a_directory_category_change() {
    for saved_first in [true, false] {
        for eligible in [true, false] {
            let server = MockServer::start().await;
            let (_dir, mut miner, _, mut pool) = miner(&server).await;
            let settings = with_streamers(&mut miner, &pool).await;
            let rust = miner.channels[0].clone();
            let mut other = rust.clone();
            other.game = Some(Game::parse(&json!({"id":"2","name":"Other"})).unwrap());
            other.drops_enabled = false;
            let (before, after) = if eligible {
                (other, rust)
            } else {
                (rust, other)
            };
            miner.replace_channels(vec![before], Instant::now(), &pool);
            miner.reselect(&settings).await;
            assert_eq!(miner.watching, Some(if eligible { 20 } else { 10 }));

            let earlier = Instant::now();
            let later = earlier + Duration::from_millis(1);
            let directory = Job::Channels {
                requested_at: earlier,
                result: Ok(vec![after.clone()]),
            };
            let mut missing = miner.streamers[1].clone();
            missing.game = None;
            miner.refresh_streamers.insert(10, later);
            let saved = Job::Streamers {
                ids: vec![10],
                requested_at: later,
                result: Ok(vec![missing]),
            };
            for job in if saved_first {
                [saved, directory]
            } else {
                [directory, saved]
            } {
                miner.complete(job, &pool).await.unwrap();
                miner.reselect(&settings).await;
            }
            assert_eq!(miner.channels[0].game_id(), after.game_id());
            assert_eq!(miner.streamers[1].game_id(), after.game_id());
            assert_eq!(miner.watching, Some(if eligible { 10 } else { 20 }));
            assert_eq!(miner.active_drop(&settings, Utc::now()).is_some(), eligible);
            pool.close().await;
        }
    }
}
