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

async fn save(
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

    let mut settings = priorities();
    save(&mut miner, &intent, &pool, &settings).await;
    assert!(miner.watching.is_none());
    assert!(miner.app.snapshot.read().await.channels.is_empty());
    miner.schedule(&settings).await;
    assert!(miner.busy.contains(&JobKind::Update));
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
    settings.streamers_to_watch.reverse();
    save(&mut miner, &intent, &pool, &settings).await;
    assert!(previous.is_cancelled());
    assert_eq!(miner.watch_channel(&settings).unwrap().identity.id, 10);
    assert!(miner.refresh_channels.is_empty());

    miner.event(Event::Offline(10)).await.unwrap();
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(20));
    miner.event(Event::Changed(10)).await.unwrap();
    miner.refresh_channels.insert(10, Instant::now());
    miner.next_watch = Instant::now() + WATCH_INTERVAL;
    miner.schedule(&settings).await;
    finish_job(&mut miner, &pool).await;
    miner.reselect(&settings).await;
    assert_eq!(miner.watching, Some(10));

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
    assert!(miner.channels.is_empty());
    miner.schedule(&settings).await;
    assert!(miner.jobs.is_empty());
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
    miner.channels[0].beacon_url = Some(format!("{}/watch", server.uri()).parse().unwrap());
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
