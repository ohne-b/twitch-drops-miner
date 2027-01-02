use super::*;

#[tokio::test]
async fn poll_from_before_a_mode_round_trip_cannot_stall_a_drop() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    miner.campaigns[0].drops[0].estimated_minutes = MAX_ESTIMATED_MINUTES - 1;
    miner.spawn(
        JobKind::Poll,
        std::future::ready(Job::Poll {
            channel: 10,
            requested_at: Instant::now(),
            result: Ok(None),
        }),
    );

    // Both saves can finish before the worker processes either notification.
    let watchtime = settings
        .patched(&json!({"mining_mode":"watchtime"}))
        .unwrap();
    let drops = watchtime.patched(&json!({"mining_mode":"drops"})).unwrap();
    miner.app.change_settings(|_| Ok(watchtime)).await.unwrap();
    miner
        .app
        .change_settings(|_| Ok(drops.clone()))
        .await
        .unwrap();
    finish_job(&mut miner, &pool).await;
    assert_eq!(
        miner.campaigns[0].drops[0].estimated_minutes,
        MAX_ESTIMATED_MINUTES - 1
    );
    assert!(miner.campaigns[0].can_mine(&drops, Utc::now()));
    assert!(!miner.refresh);
    pool.close().await;
}

#[tokio::test]
async fn pause_releases_the_poll_slot_without_losing_a_manual_reward() {
    let server = MockServer::start().await;
    for coalesced in [false, true] {
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = select(&mut miner).await;
        miner.manual = Some(ManualSelection::new(10, None));
        let now = Instant::now();
        miner.apply_poll(10, now, Some(&("drop-one".into(), 13)), &settings, now);
        miner.spawn(JobKind::Poll, std::future::pending());
        let poll = miner.poll_cancel.clone();
        let paused = settings.patched(&json!({"mining_paused":true})).unwrap();
        if !coalesced {
            miner.reselect(&paused).await;
            assert!(poll.is_cancelled());
        }
        let resumed = paused.patched(&json!({"mining_paused":false})).unwrap();
        *miner.app.settings.write().await = resumed.clone();
        miner.reselect(&resumed).await;
        assert!(poll.is_cancelled());
        assert!(!miner.poll_cancel.is_cancelled());
        finish_job(&mut miner, &pool).await;
        assert!(miner.active_drop(&resumed, Utc::now()).is_some());
        miner.schedule(&resumed).await;
        assert!(miner.busy.contains(&JobKind::Watch));
        miner.cancel_watch();
        finish_job(&mut miner, &pool).await;
        pool.close().await;
    }
}

#[tokio::test]
async fn stale_polls_cannot_delay_resume_or_change_progress_activity() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let requested_at = Instant::now();
    let poll = |result| Job::Poll {
        channel: 10,
        requested_at,
        result,
    };
    miner
        .complete(poll(Err(TwitchError::Network)), &pool)
        .await
        .unwrap();
    let activity = miner.app.snapshot.read().await.activity.clone();
    assert!(
        activity
            .iter()
            .any(|entry| !entry.recovered && entry.channel_id == Some(10))
    );
    let resumed = settings
        .patched(&json!({"mining_paused":true}))
        .unwrap()
        .patched(&json!({"mining_paused":false}))
        .unwrap();
    *miner.app.settings.write().await = resumed.clone();
    let retry = Instant::now();
    miner.next_retry = retry;
    for reselected in [false, true] {
        if reselected {
            miner.reselect(&resumed).await;
        }
        miner
            .complete(poll(Err(TwitchError::Network)), &pool)
            .await
            .unwrap();
        miner.complete(poll(Ok(None)), &pool).await.unwrap();
        assert_eq!(miner.next_retry, retry);
        assert_eq!(miner.app.snapshot.read().await.activity, activity);
        for error in [TwitchError::Unauthorized, TwitchError::Cancelled] {
            assert_eq!(miner.complete(poll(Err(error)), &pool).await, Err(error));
        }
    }
    pool.close().await;
}

#[tokio::test]
async fn queued_polls_cannot_estimate_after_resume_but_keep_session_errors() {
    let server = MockServer::start().await;
    for error in [
        None,
        Some(TwitchError::Unauthorized),
        Some(TwitchError::Cancelled),
    ] {
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = select(&mut miner).await;
        miner.spawn(JobKind::Poll, async move {
            Job::Poll {
                channel: 10,
                requested_at: Instant::now(),
                result: error.map_or(Ok(None), Err),
            }
        });
        // A terminal response was already queued. Otherwise the task has
        // not run yet and would timestamp an obsolete poll after resume.
        let ready = if error.is_some() {
            miner.jobs.join_next().await
        } else {
            None
        };
        let paused = settings.patched(&json!({"mining_paused":true})).unwrap();
        let resumed = paused.patched(&json!({"mining_paused":false})).unwrap();
        miner.reselect(&resumed).await;
        *miner.app.settings.write().await = resumed;
        let completed = match ready {
            Some(job) => job,
            None => miner.jobs.join_next().await.unwrap(),
        };
        assert_eq!(
            miner.finish_job(completed, &pool).await,
            error.map_or(Ok(()), Err)
        );
        assert_eq!(miner.campaigns[0].drops[0].estimated_minutes, 0);
        pool.close().await;
    }
}

#[tokio::test]
async fn empty_current_drop_preserves_watching_polling_and_account_evidence() {
    for manual in [false, true] {
        for claim_wait in [false, true] {
            let server = MockServer::start().await;
            gql_mock(&server, |q| {
                assert_eq!(q["operationName"], "DropCurrentSessionContext");
                json!({"data":{"currentUser":{"dropCurrentSession":{
                    "__typename":"DropCurrentSession", "channel":null,
                    "currentMinutesWatched":0, "dropID":"", "game":null,
                    "requiredMinutesWatched":0
                }}}})
            })
            .await;
            Mock::given(method("POST"))
                .and(path("/beacon"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            let (dir, mut miner, _intent, mut pool) = miner(&server).await;
            let settings = select(&mut miner).await;
            if manual {
                miner.manual = Some(ManualSelection::new(10, Some(Duration::from_secs(60))));
            }
            let selection = miner.manual;
            if claim_wait {
                miner.claim_wait = Some(("previous-reward".into(), Instant::now(), 0));
            }
            miner.channels[0].beacon_url =
                Some(format!("{}/beacon", server.uri()).parse().unwrap());
            miner.next_watch = Instant::now() + WATCH_INTERVAL;
            let watch_due = miner.next_watch;
            let retry_due = miner.next_retry;
            let console = miner.app.snapshot.read().await.console.clone();
            miner.poll_at = Some(Instant::now());
            miner.schedule(&settings).await;
            assert!(miner.busy.contains(&JobKind::Poll));
            finish_job(&mut miner, &pool).await;

            assert_eq!(miner.next_retry, retry_due, "no error-triggered backoff");
            assert_eq!(miner.app.snapshot.read().await.console, console);
            assert_eq!(miner.watching, Some(10));
            assert_eq!(miner.manual, selection);
            assert!(miner.claim_wait.is_none());
            assert!(miner.last_progress.is_none());
            let drop = &miner.campaigns[0].drops[0];
            assert_eq!(drop.confirmed_minutes, 12);
            assert!(drop.confirmed_at.is_some());
            assert!(!drop.claimed);
            assert!(drop.claim_id.is_none());
            assert_eq!(drop.estimated_minutes, u32::from(!manual && !claim_wait));
            assert_eq!(History::load(dir.path()).total(), 0);
            if claim_wait {
                assert!(
                    miner.next_watch <= Instant::now(),
                    "claim wait releases watching"
                );
            } else {
                assert_eq!(miner.next_watch, watch_due, "keep normal watch cadence");
                miner.schedule(&settings).await;
                assert!(miner.jobs.is_empty(), "do not send an early watch event");
                miner.next_watch = Instant::now();
            }
            miner.schedule(&settings).await;
            assert!(miner.busy.contains(&JobKind::Watch));
            finish_job(&mut miner, &pool).await;
            assert!(
                miner.poll_at.is_some(),
                "acknowledged watches keep progress polling"
            );
            miner.poll_at = Some(Instant::now());
            miner.schedule(&settings).await;
            assert!(miner.busy.contains(&JobKind::Poll));
            finish_job(&mut miner, &pool).await;
            assert_eq!(miner.next_retry, retry_due);
            pool.close().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn unknown_progress_requests_inventory_without_fabricating_rewards_or_repeated_scans() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner
        .event(Event::Progress {
            id: "unknown".into(),
            minutes: 1,
        })
        .await
        .unwrap();
    assert!(miner.refresh);
    assert!(miner.last_progress.is_none());
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);
    miner.refresh = false;
    miner
        .event(Event::Progress {
            id: "another-unknown".into(),
            minutes: 2,
        })
        .await
        .unwrap();
    assert!(!miner.refresh);
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(!miner.confirm("unknown", 3, &Settings::default()));
    assert!(miner.refresh);
    pool.close().await;
}

#[tokio::test]
async fn progress_stays_confirmed_only_with_account_evidence_and_stalls_at_fifteen_estimates() {
    for report in [None, Some(("unknown-drop", 12)), Some(("claimed-drop", 60))] {
        let server = MockServer::start().await;
        let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
        if report == Some(("claimed-drop", 60)) {
            let mut claimed = miner.campaigns[0].drops[0].clone();
            claimed.id = "claimed-drop".into();
            claimed.mark_claimed(Utc::now());
            miner.campaigns[0].drops.insert(0, claimed);
        }
        let target = miner.campaigns[0].drops.len() - 1;
        let settings = select(&mut miner).await;
        let confirmed = miner.campaigns[0].drops[target].confirmed_at;
        for estimate in 1..=15 {
            miner
                .complete(
                    Job::Poll {
                        requested_at: Instant::now(),
                        channel: 10,
                        result: Ok(report.map(|(id, minutes)| (id.into(), minutes))),
                    },
                    &pool,
                )
                .await
                .unwrap();
            let drop = &miner.campaigns[0].drops[target];
            assert_eq!(drop.estimated_minutes, estimate, "report={report:?}");
            assert_eq!(drop.confirmed_minutes, 12, "report={report:?}");
            assert_eq!(drop.confirmed_at, confirmed, "report={report:?}");
            assert!(!drop.claimed, "report={report:?}");
            miner.reselect(&settings).await;
            assert_eq!(
                miner.watching,
                (estimate < 15).then_some(10),
                "report={report:?}, estimate={estimate}"
            );
        }
        miner
            .event(Event::Progress {
                id: "drop-one".into(),
                minutes: 28,
            })
            .await
            .unwrap();
        assert_eq!(miner.campaigns[0].drops[target].estimated_minutes, 0);
        assert_eq!(miner.campaigns[0].drops[target].confirmed_minutes, 28);
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10), "report={report:?}");
        pool.close().await;
    }
}

#[tokio::test]
async fn conflicting_live_progress_uses_inventory_and_keeps_watching_until_reconciled() {
    let server = MockServer::start().await;
    let (dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    miner.confirm("drop-one", 42, &settings);
    let requested_at = Utc::now();
    let mut record = campaign_json("one");
    record["timeBasedDrops"][0]["self"]["currentMinutesWatched"] = json!(23);
    let campaign = Campaign::parse(&record, &HashMap::new(), Utc::now()).unwrap();
    let confirmed_at = campaign.drops[0].confirmed_at;
    miner
        .complete(
            Job::Inventory {
                requested_at,
                refresh_sequence: 0,
                result: Ok(Inventory {
                    campaigns: vec![campaign],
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
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 23);
    // Both live sources must remain provisional, including reported completion.
    miner
        .event(Event::Progress {
            id: "drop-one".into(),
            minutes: 43,
        })
        .await
        .unwrap();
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
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    let snapshot = miner.app.snapshot.read().await;
    let progress = snapshot.current_drop.as_ref().unwrap();
    assert_eq!(progress.confirmed_minutes, 23);
    assert_eq!(progress.confirmed_at, confirmed_at);
    assert_eq!(snapshot.campaigns[0].drops[0].confirmed_minutes, 23);
    assert_eq!(miner.watching, Some(10));
    assert_eq!(History::load(dir.path()).total(), 0);
    drop(snapshot);
    // Missing live reports must not accumulate enough estimates to stop this reward.
    for _ in 0..MAX_ESTIMATED_MINUTES + 1 {
        assert!(!miner.campaigns[0].bump_estimates(&settings, Utc::now()));
    }
    assert!(miner.campaigns[0].can_watch(&miner.channels[0], &settings, Utc::now()));
    // Only account completion resolves the disagreement; it is still not a claim.
    record["timeBasedDrops"][0]["self"]["currentMinutesWatched"] = json!(60);
    miner
        .complete(
            Job::Inventory {
                requested_at: Utc::now(),
                refresh_sequence: 0,
                result: Ok(Inventory {
                    campaigns: vec![Campaign::parse(&record, &HashMap::new(), Utc::now()).unwrap()],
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
    miner.reselect(&settings).await;
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 60);
    assert!(miner.watching.is_none());
    assert!(!miner.campaigns[0].drops[0].claimed);
    assert_eq!(History::load(dir.path()).total(), 0);
    pool.close().await;
}

#[tokio::test]
async fn disputed_progress_survives_partial_refresh_and_same_account_renewal() {
    let server = MockServer::start().await;
    let (_dir, mut miner, intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    let drop = &mut miner.campaigns[0].drops[0];
    drop.confirm(23, Utc::now());
    drop.reported_minutes = Some(42);
    drop.progress_disputed = true;
    let inventory = |campaigns, available| Job::Inventory {
        requested_at: Utc::now(),
        refresh_sequence: 0,
        result: Ok(Inventory {
            campaigns,
            status: InventoryStatus {
                available,
                ..Default::default()
            },
            awards: HashMap::new(),
            rejected_account_ids: HashSet::new(),
        }),
    };
    miner
        .complete(inventory(vec![], false), &pool)
        .await
        .unwrap();
    assert!(miner.campaigns[0].drops[0].progress_disputed);
    miner.confirm("drop-one", 43, &settings);
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 23);
    // A public catalog record also supplies no new account evidence.
    let mut record = campaign_json("one");
    record["timeBasedDrops"][0]["self"] = serde_json::Value::Null;
    let public = Campaign::parse(&record, &HashMap::new(), Utc::now()).unwrap();
    miner
        .complete(inventory(vec![public], true), &pool)
        .await
        .unwrap();
    assert!(miner.campaigns[0].drops[0].progress_disputed);
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 23);

    let saved = miner.resume();
    miner.campaigns.clear();
    miner.restore(&saved);
    assert!(miner.campaigns[0].drops[0].progress_disputed);
    miner.confirm("drop-one", 60, &settings);
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 23);
    let mut other_account = miner.resume();
    other_account.user_id = Some(miner.client.user_id + 1);
    miner.campaigns.clear();
    miner.restore(&other_account);
    assert!(miner.campaigns.is_empty());
    miner.restore(&saved);
    // Neither a different campaign nor a replaced reward inherits a live counter.
    let other = Campaign::parse(&campaign_json("other"), &HashMap::new(), Utc::now()).unwrap();
    miner
        .complete(inventory(vec![other], true), &pool)
        .await
        .unwrap();
    assert!(!miner.campaigns[0].drops[0].progress_disputed);
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 12);

    miner.campaigns.clear();
    miner.restore(&saved);
    intent.send_modify(|intent| intent.clear += 1);
    miner.apply_intent(&pool).await;
    assert!(miner.resume().disputed_campaigns.is_empty());
    pool.close().await;
}

#[tokio::test(start_paused = true)]
async fn disputed_progress_retries_once_per_minute_without_claim_status_or_estimates() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    miner.status.checked_at = Some(Utc::now());
    let drop = &mut miner.campaigns[0].drops[0];
    drop.confirm(23, Utc::now());
    drop.reported_minutes = Some(42);
    drop.progress_disputed = true;
    miner.next_watch = Instant::now() + Duration::from_secs(600);
    miner.next_progress_refresh = Instant::now() + Duration::from_secs(60);
    miner.busy.insert(JobKind::Inventory);
    // Channel loss should show waiting for a channel, not waiting for a claim.
    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    miner.publish(&settings).await.unwrap();
    assert_eq!(
        miner.app.snapshot.read().await.mining.state,
        crate::dto::MiningState::WaitingChannel
    );
    tokio::time::advance(Duration::from_secs(59)).await;
    miner.schedule(&settings).await;
    assert!(!miner.refresh);
    tokio::time::advance(Duration::from_secs(1)).await;
    miner.schedule(&settings).await;
    assert!(miner.refresh);
    miner.refresh = false;
    miner
        .complete(
            Job::Inventory {
                requested_at: Utc::now(),
                refresh_sequence: 0,
                result: Err(TwitchError::Network),
            },
            &pool,
        )
        .await
        .unwrap();
    for _ in 0..5 {
        miner.confirm("drop-one", 60, &settings);
        miner.schedule(&settings).await;
        assert!(!miner.refresh);
    }
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 23);
    assert!(miner.campaigns[0].drops[0].progress_disputed);
    tokio::time::advance(Duration::from_secs(60)).await;
    miner.schedule(&settings).await;
    assert!(miner.refresh);
    miner.refresh = false;
    miner.campaigns[0].ends_at = Utc::now() - chrono::Duration::hours(24);
    tokio::time::advance(Duration::from_secs(60)).await;
    miner.schedule(&settings).await;
    assert!(
        !miner.refresh,
        "expired disputes must stop reconciling at the claim deadline"
    );
    pool.close().await;
}

#[tokio::test]
async fn inventory_refresh_cannot_replace_progress_confirmed_after_the_request_started() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let before = Utc::now() - chrono::Duration::seconds(1);
    miner.confirm("drop-one", 31, &Settings::default());
    miner.campaigns[0].drops[0].estimated_minutes = MAX_ESTIMATED_MINUTES;
    let inventory = Inventory {
        rejected_account_ids: HashSet::new(),
        awards: HashMap::new(),
        campaigns: vec![
            Campaign::parse(&campaign_json("one"), &HashMap::new(), Utc::now()).unwrap(),
        ],
        status: InventoryStatus {
            available: true,
            ..InventoryStatus::default()
        },
    };
    miner
        .complete(
            Job::Inventory {
                refresh_sequence: 0,
                result: Ok(inventory),
                requested_at: before,
            },
            &pool,
        )
        .await
        .unwrap();
    assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 31);
    assert_eq!(
        miner.campaigns[0].drops[0].estimated_minutes,
        MAX_ESTIMATED_MINUTES
    );
    miner.publish(&Settings::default()).await.unwrap();
    assert_eq!(
        miner.app.snapshot.read().await.campaigns[0].drops[0].confirmed_minutes,
        31
    );
    pool.close().await;
}

fn add_successor(miner: &mut Mining) {
    let mut next = miner.campaigns[0].drops[0].clone();
    next.id = "next".into();
    next.prerequisites = vec!["drop-one".into()];
    next.confirmed_minutes = 0;
    miner.campaigns[0].drops.push(next);
}

#[tokio::test(start_paused = true)]
async fn duplicate_disputed_minutes_above_the_requirement_leave_fresh_polls_intact() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    add_successor(&mut miner);
    let previous = &mut miner.campaigns[0].drops[0];
    previous.reported_minutes = Some(59);
    previous.progress_disputed = true;
    miner.confirm("next", 4, &settings);
    let displayed = miner.last_progress.clone();
    let before = Instant::now();
    miner.claim_wait = Some(("other".into(), before, 0));
    tokio::time::advance(Duration::from_secs(1)).await;
    miner.confirm("drop-one", 61, &settings);
    assert!(!miner.apply_poll(10, before, None, &settings, Instant::now()));

    let fresh = Instant::now();
    for minutes in [60, 61, u32::MAX] {
        tokio::time::advance(Duration::from_secs(1)).await;
        miner.confirm("drop-one", minutes, &settings);
        assert_eq!(miner.last_progress, displayed);
    }
    let previous = &miner.campaigns[0].drops[0];
    assert_eq!(previous.reported_minutes, Some(60));
    assert_eq!(previous.confirmed_minutes, 12);
    assert!(previous.progress_disputed);
    assert!(miner.apply_poll(10, fresh, None, &settings, Instant::now()));
    assert!(miner.claim_wait.is_none());
    pool.close().await;
}

#[tokio::test(start_paused = true)]
async fn successor_completion_retires_older_polls_before_prerequisite_claim_evidence() {
    let server = MockServer::start().await;
    for previous in [59, 0] {
        let (_dir, mut miner, _, mut pool) = miner(&server).await;
        let settings = fallback::with_streamers(&mut miner, &pool).await;
        add_successor(&mut miner);
        miner.confirm("drop-one", 60, &settings);
        let mut other =
            Campaign::parse(&campaign_json("other"), &HashMap::new(), Utc::now()).unwrap();
        other.drops[0].estimated_minutes = MAX_ESTIMATED_MINUTES - 1;
        miner.campaigns.push(other);
        if previous > 0 {
            miner.confirm("next", previous, &settings);
            assert_eq!(
                miner.active_drop(&settings, Utc::now()).unwrap().1.id,
                "next"
            );
        }
        assert!(!miner.progress_eligible("next", 10, &settings));
        let requested_at = Instant::now();
        tokio::time::advance(Duration::from_secs(1)).await;
        miner.confirm("next", 60, &settings);
        assert!(!miner.campaigns[0].drops[0].claimed);
        assert_eq!(miner.campaigns[0].drops[1].confirmed_minutes, 60);
        assert!(!miner.apply_poll(10, requested_at, None, &settings, Instant::now()));
        miner.reselect(&settings).await;
        assert_eq!(miner.watching, Some(10));
        assert_eq!(
            miner.active_drop(&settings, Utc::now()).unwrap().1.id,
            "drop-other"
        );
        assert_eq!(
            miner.campaigns[1].drops[0].estimated_minutes,
            MAX_ESTIMATED_MINUTES - 1
        );
        pool.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn parallel_completion_retires_old_polls_without_changing_the_active_reward() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _, mut pool) = miner(&server).await;
    let settings = fallback::with_streamers(&mut miner, &pool).await;
    let mut second =
        Campaign::parse(&campaign_json("second"), &HashMap::new(), Utc::now()).unwrap();
    second.drops[0].confirmed_minutes = 59;
    miner.campaigns.push(second);
    miner.confirm("drop-one", 13, &settings);
    let displayed = miner.last_progress.clone();
    tokio::time::advance(WATCH_INTERVAL).await;
    let requested_at = Instant::now();
    miner.campaigns[0].drops[0].estimated_minutes = MAX_ESTIMATED_MINUTES - 1;
    let retry = miner.next_retry;
    let activity = miner.app.snapshot.read().await.activity.clone();

    tokio::time::advance(Duration::from_secs(1)).await;
    miner.confirm("drop-second", 60, &settings);
    assert_eq!(miner.last_progress, displayed);
    miner
        .complete(
            Job::Poll {
                channel: 10,
                requested_at,
                result: Err(TwitchError::Network),
            },
            &pool,
        )
        .await
        .unwrap();
    miner.reselect(&settings).await;
    assert_eq!(
        miner.watching,
        Some(10),
        "an old poll triggered idle fallback"
    );
    assert_eq!(
        miner.campaigns[0].drops[0].estimated_minutes,
        MAX_ESTIMATED_MINUTES - 1
    );
    assert_eq!(miner.next_retry, retry);
    assert_eq!(miner.app.snapshot.read().await.activity, activity);

    // A reply from before completion cannot release a claim wait. A duplicate
    // completion still lets the next poll through.
    let now = Instant::now();
    miner.claim_wait = Some(("previous".into(), now, 0));
    miner.next_watch = now + WATCH_INTERVAL;
    assert!(!miner.apply_poll(10, requested_at, None, &settings, now));
    assert!(miner.claim_wait.is_some());
    assert_eq!(miner.next_watch, now + WATCH_INTERVAL);
    tokio::time::advance(Duration::from_secs(1)).await;
    miner.confirm("drop-second", 60, &settings);
    assert!(miner.apply_poll(10, now, None, &settings, Instant::now()));
    assert!(miner.claim_wait.is_none());
    pool.close().await;
}

#[tokio::test(start_paused = true)]
async fn late_poll_cannot_erase_newer_pubsub_progress() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    select(&mut miner).await;
    let requested_at = Instant::now();
    let poll = |result| Job::Poll {
        requested_at,
        channel: 10,
        result,
    };
    miner
        .complete(poll(Err(TwitchError::Network)), &pool)
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    miner
        .event(Event::Progress {
            id: "drop-one".into(),
            minutes: 31,
        })
        .await
        .unwrap();
    let retry = miner.next_retry;
    let activity = miner.app.snapshot.read().await.activity.clone();
    let wait = Some(("previous".into(), requested_at, 0));
    miner.claim_wait = wait.clone();
    miner.next_watch = requested_at + WATCH_INTERVAL;
    for result in [Err(TwitchError::Network), Ok(Some(("drop-one".into(), 12)))] {
        miner.complete(poll(result), &pool).await.unwrap();
        assert_eq!(miner.next_retry, retry);
        assert_eq!(miner.app.snapshot.read().await.activity, activity);
        assert_eq!(miner.claim_wait, wait);
        assert_eq!(miner.next_watch, requested_at + WATCH_INTERVAL);
        assert_eq!(miner.campaigns[0].drops[0].confirmed_minutes, 31);
    }
    // A fresh response still releases the claim wait and recovers the error.
    miner
        .complete(
            Job::Poll {
                requested_at: Instant::now(),
                channel: 10,
                result: Ok(None),
            },
            &pool,
        )
        .await
        .unwrap();
    assert!(miner.claim_wait.is_none());
    assert!(miner.next_watch <= Instant::now());
    assert!(
        miner
            .app
            .snapshot
            .read()
            .await
            .activity
            .iter()
            .any(|entry| entry.recovered && entry.channel_id == Some(10))
    );
    pool.close().await;
}

#[tokio::test]
async fn claimed_reward_stays_complete_after_delayed_progress_event() {
    let server = MockServer::start().await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    miner.campaigns[0].drops[0].mark_claimed(Utc::now());
    miner
        .event(Event::Progress {
            id: "drop-one".into(),
            minutes: 12,
        })
        .await
        .unwrap();
    let minutes = miner.campaigns[0].drops[0].confirmed_minutes;
    let claimed = miner.campaigns[0].drops[0].claimed;
    pool.close().await;
    assert!(claimed);
    assert_eq!(minutes, 60, "claimed reward now shows partial progress");
}

#[tokio::test]
async fn estimate_ceiling_fetches_inventory_and_resumes_watching() {
    let server = MockServer::start().await;
    gql_mock(&server, |query| {
        assert_eq!(query["operationName"], "Inventory");
        json!({"data":{"currentUser":{"inventory":{
            "dropCampaignsInProgress":[campaign_json("one")], "gameEventDrops":[]
        }}}})
    })
    .await;
    let (_dir, mut miner, _intent, mut pool) = miner(&server).await;
    let settings = select(&mut miner).await;
    for _ in 0..MAX_ESTIMATED_MINUTES {
        miner
            .complete(
                Job::Poll {
                    requested_at: Instant::now(),
                    channel: 10,
                    result: Ok(None),
                },
                &pool,
            )
            .await
            .unwrap();
    }
    miner.reselect(&settings).await;
    assert!(miner.watching.is_none());
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.url.path() == "/gql")
            .count(),
        1,
        "stall recovery must fetch account inventory before the periodic refresh"
    );
    let drop = &miner.campaigns[0].drops[0];
    assert_eq!(drop.estimated_minutes, 0);
    assert_eq!(drop.confirmed_minutes, 12);
    assert!(!drop.claimed);
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));
    pool.close().await;
}
