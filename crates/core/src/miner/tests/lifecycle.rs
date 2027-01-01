use super::*;

#[tokio::test]
async fn directory_cancels_abandoned_channel_queries_and_ends_with_its_generation() {
    use crate::app::commands::{ChannelQuery, DirectoryRequest, GameQuery};
    let server = MockServer::start().await;
    Mock::given(path("/helix/search/channels"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data":[]}))
                .set_delay(Duration::from_secs(30)),
        )
        .mount(&server)
        .await;
    let client = TwitchClient::new(Arc::new(http(&server)), &session());
    let (sender, requests) = mpsc::channel(4);
    let run = tokio::spawn(session::read_directory(client.clone(), requests));
    let (complete, result) = oneshot::channel();
    sender
        .send(DirectoryRequest::Channels {
            query: ChannelQuery {
                search: "first".into(),
            },
            complete,
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while server.received_requests().await.unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(result);
    server.reset().await;
    Mock::given(path("/helix/search/categories"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[]})))
        .mount(&server)
        .await;
    let (complete, result) = oneshot::channel();
    sender
        .send(DirectoryRequest::Games {
            query: GameQuery::Search("second".into()),
            complete,
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), result)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_empty()
    );
    client.http.cancel.cancel();
    assert_eq!(run.await.unwrap(), Err(TwitchError::Cancelled));
    assert!(sender.is_closed());
}

#[tokio::test]
async fn profile_survives_network_renewal_but_not_logout_or_account_changes() {
    let server = MockServer::start().await;
    let (_dir, mining, _intent, mut pool) = miner(&server).await;
    let profile = crate::dto::AccountProfile {
        display_name: "Miner".into(),
        ..Default::default()
    };
    session::publish_login(
        &mining.app,
        Login {
            user_id: Some(42),
            profile: Some(profile.clone()),
            ..Default::default()
        },
    )
    .await;
    session::publish_login(
        &mining.app,
        Login {
            user_id: Some(42),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        mining.app.snapshot.read().await.login.profile,
        Some(profile)
    );
    session::publish_login(
        &mining.app,
        Login {
            user_id: Some(43),
            ..Default::default()
        },
    )
    .await;
    assert!(mining.app.snapshot.read().await.login.profile.is_none());
    gql_mock(
        &server,
        |_| json!({"data":{"user":{"id":"42","login":"miner"}}}),
    )
    .await;
    session::refresh_profile(mining.app.clone(), mining.client.clone())
        .await
        .unwrap();
    assert!(
        mining.app.snapshot.read().await.login.profile.is_none(),
        "late data cannot replace a different account"
    );
    reset_session(&mining.app).await;
    session::refresh_profile(mining.app.clone(), mining.client.clone())
        .await
        .unwrap();
    assert!(
        mining.app.snapshot.read().await.login.profile.is_none(),
        "late data cannot undo logout"
    );
    pool.close().await;
}

#[tokio::test]
async fn public_page_rejection_keeps_the_validated_saved_session() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oauth2/validate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(validation()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/streamer"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&server)
        .await;
    gql_mock(&server, |q| match q["operationName"].as_str().unwrap() {
        "PlaybackAccessToken" => json!({"data":{"streamPlaybackAccessToken":null}}),
        "AccountProfile" | "AccountBadges" => json!({"data":null}),
        "Inventory" => {
            let mut campaign = campaign_json("one");
            campaign["allow"] = json!({"isEnabled":true,"channels":[{"id":"10","login":"streamer","displayName":"Streamer"}]});
            json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[campaign],"gameEventDrops":[]}}}})
        },
        "VideoPlayerStreamInfoOverlayChannel" => json!({"data":{"user":{"id":"10","login":"streamer","displayName":"Streamer","stream":{"id":"stream1","viewersCount":100},"broadcastSettings":{"game":{"id":"1","name":"Rust","slug":"rust"}}}}}),
        "DropsHighlightService_AvailableDrops" => json!({"data":{"channel":{"viewerDropCampaigns":[{"id":"one"}]}}}),
        other => panic!("unexpected query {other}"),
    }).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, commands) = App::open(dir.path().to_owned()).unwrap();
    app.settings.write().await.games_to_watch = vec!["Rust".into()];
    session().save(dir.path()).unwrap();
    let mut miner = Miner::new(app.clone(), commands);
    miner.endpoints = Endpoints::mock(&server.uri());
    let worker = tokio::spawn(miner.run());
    let recovered = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if Session::load(dir.path()).unwrap().is_none() {
                break false;
            }
            if app
                .snapshot
                .read()
                .await
                .console
                .iter()
                .any(|line| line.contains("HTTP 403"))
            {
                break true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    app.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(recovered, Ok(true));
    assert_eq!(
        Session::load(dir.path()).unwrap().unwrap().access_token,
        session().access_token
    );
}

#[tokio::test]
async fn concurrent_logout_and_shutdown_drain_owned_work_before_removing_only_twitch_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let (app, commands) = App::open(dir.path().to_owned()).unwrap();
    session().save(dir.path()).unwrap();
    std::fs::write(dir.path().join("cookies.jar"), b"rollback copy").unwrap();
    let settings = Settings::default()
        .patched(&json!({"games_to_watch":["Rust"]}))
        .unwrap();
    app.data.save_settings(&settings).unwrap();
    let campaign = Campaign::parse(&campaign_json("history"), &HashMap::new(), Utc::now()).unwrap();
    app.history
        .lock()
        .await
        .record(campaign.history_entry(&campaign.drops[0], Utc::now()))
        .unwrap();
    let mut owner = Miner::new(app.clone(), commands);
    let cancel = CancellationToken::new();
    let stopped = cancel.clone();
    let complete = Arc::new(Notify::new());
    let released = complete.clone();
    let (drained, drained_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        stopped.cancelled().await;
        released.notified().await;
        let _ = drained.send(());
        Ok(())
    });
    let generation = Generation {
        cancel,
        confirmed: Arc::new(Notify::new()),
        retry: Arc::new(Notify::new()),
        task,
    };
    let (first, first_result) = oneshot::channel();
    let logout = tokio::spawn(async move {
        owner.logout(generation, first).await;
    });
    let second_app = app.clone();
    let second = tokio::spawn(async move { second_app.command(Command::Logout).await });
    let shutdown_app = app.clone();
    let shutdown = tokio::spawn(async move { shutdown_app.command(Command::Shutdown).await });
    tokio::time::timeout(Duration::from_secs(3), app.shutdown.cancelled())
        .await
        .unwrap();
    assert!(Session::load(dir.path()).unwrap().is_some());
    complete.notify_one();
    drained_rx.await.unwrap();
    first_result.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    shutdown.await.unwrap().unwrap();
    logout.await.unwrap();
    assert!(Session::load(dir.path()).unwrap().is_none());
    assert_eq!(
        std::fs::read(dir.path().join("cookies.jar")).unwrap(),
        b"rollback copy"
    );
    assert_eq!(History::load(dir.path()).total(), 1);
    assert_eq!(app.data.settings().unwrap().games_to_watch, vec!["Rust"]);
}

#[tokio::test]
async fn full_owner_authenticates_saved_session_and_logout_cancels_inventory_before_new_device_flow()
 {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/oauth2/validate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(validation()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/oauth2/device")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"device_code":"private","user_code":"NEWCODE","verification_uri":"https://www.twitch.tv/activate","interval":1,"expires_in":60}))).mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/gql"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(30))
                .set_body_json(json!({"data":{"currentUser":{"inventory":{}}}})),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let (app, commands) = App::open(dir.path().to_owned()).unwrap();
    session().save(dir.path()).unwrap();
    let mut miner = Miner::new(app.clone(), commands);
    miner.endpoints = Endpoints::mock(&server.uri());
    let worker = tokio::spawn(miner.run());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.url.path() == "/gql")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), app.command(Command::Logout))
        .await
        .unwrap()
        .unwrap();
    assert!(Session::load(dir.path()).unwrap().is_none());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if app
                .snapshot
                .read()
                .await
                .login
                .oauth_pending
                .as_ref()
                .is_some_and(|v| v.code == "NEWCODE")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(app.snapshot.read().await.campaigns.is_empty());
    app.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(Session::load(dir.path()).unwrap().is_none());
}

#[tokio::test]
async fn shutdown_before_queued_logout_still_removes_credentials() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let (app, _unused) = App::open(dir.path().to_owned()).unwrap();
    session().save(dir.path()).unwrap();
    let (sender, commands) = mpsc::channel(4);
    let (shutdown, shutdown_result) = oneshot::channel();
    let (logout, logout_result) = oneshot::channel();
    sender
        .send(CommandRequest {
            command: Command::Shutdown,
            complete: shutdown,
        })
        .await
        .unwrap();
    sender
        .send(CommandRequest {
            command: Command::Logout,
            complete: logout,
        })
        .await
        .unwrap();
    let owner = Miner {
        app,
        commands,
        endpoints: Endpoints::mock(&server.uri()),
    };
    tokio::time::timeout(Duration::from_secs(3), owner.run())
        .await
        .unwrap()
        .unwrap();
    shutdown_result.await.unwrap().unwrap();
    let result = logout_result.await;
    assert!(
        Session::load(dir.path()).unwrap().is_none(),
        "queued logout was dropped after shutdown; result={result:?}"
    );
}

#[tokio::test]
async fn corrupt_twitch_session_can_reach_fresh_device_login() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/oauth2/device")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"device_code":"private","user_code":"NEWCODE","verification_uri":"https://www.twitch.tv/activate","interval":1,"expires_in":60}))).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, _commands) = App::open(dir.path().to_owned()).unwrap();
    std::fs::write(dir.path().join("twitch_session.json"), b"{broken").unwrap();
    let owned = app.clone();
    let cancel = CancellationToken::new();
    let stopped = cancel.clone();
    let endpoints = Endpoints::mock(&server.uri());
    let task = tokio::spawn(async move {
        authenticate(
            &owned,
            &Settings::default(),
            &endpoints,
            &stopped,
            &Notify::new(),
        )
        .await
    });
    let available = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if app.snapshot.read().await.login.oauth_pending.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .is_ok();
    cancel.cancel();
    let _ = task.await;
    assert!(
        available,
        "invalid session endlessly retries storage instead of offering device login"
    );
}

#[tokio::test]
async fn hourly_token_validation_preserves_manual_choice_and_inventory_deadline() {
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
    gql_mock(&server,|q|match q["operationName"].as_str().unwrap(){
        "PlaybackAccessToken" => json!({"data":{"streamPlaybackAccessToken":null}}),
        "AccountProfile" | "AccountBadges" => json!({"data":null}),
        "Inventory"=>json!({"data":{"currentUser":{"inventory":{"dropCampaignsInProgress":[campaign_json("one")],"gameEventDrops":[]}}}}),
        "DirectoryPage_Game"=>json!({"data":{"game":{"streams":{"edges":[
            {"node":{"id":"b1","broadcaster":{"id":"10","login":"first","displayName":"First"},"game":{"id":"1","name":"Rust"},"viewersCount":100}},
            {"node":{"id":"b2","broadcaster":{"id":"11","login":"second","displayName":"Second"},"game":{"id":"1","name":"Rust"},"viewersCount":50}}
        ]}}}}),
        "DropCurrentSessionContext"=>json!({"data":{"currentUser":{"dropCurrentSession":{"channel":{"id":"11"},"dropID":"drop-one","currentMinutesWatched":12}}}}),
        "VideoPlayerStreamInfoOverlayChannel"=>json!({"data":{"user":{"id":"11","displayName":"Second","stream":{"id":"b2"},"broadcastSettings":{"game":{"id":"1","name":"Rust"}}}}}),
        "DropsHighlightService_AvailableDrops"=>json!({"data":{"channel":{"viewerDropCampaigns":[{"id":"one"}]}}}),
        other=>panic!("unexpected operation {other}"),
    }).await;
    let dir = tempfile::tempdir().unwrap();
    let (app, commands) = App::open(dir.path().to_owned()).unwrap();
    {
        let mut settings = app.settings.write().await;
        settings.games_to_watch = vec!["Rust".into()];
        settings.minimum_refresh_interval_minutes = 1440;
    }
    session().save(dir.path()).unwrap();
    let owner = Miner {
        app: app.clone(),
        commands,
        endpoints: Endpoints::mock(&server.uri()),
    };
    let worker = tokio::spawn(owner.run());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if app.snapshot.read().await.channels.len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    app.command(Command::SelectChannel(
        11,
        Some(Duration::from_secs(5400)),
        0,
    ))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = app.snapshot.read().await;
            if state.manual_mode.active && state.channels.iter().any(|c| c.id == 11 && c.watching) {
                break;
            }
            drop(state);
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
        loop {
            let revalidated = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == "/oauth2/validate")
                .count()
                >= 2;
            let profile_refreshed = validation::calls(&server, "AccountProfile").await >= 2;
            let state = app.snapshot.read().await;
            if revalidated && profile_refreshed && state.channels.len() == 2 {
                break;
            }
            drop(state);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let state = app.snapshot.read().await.clone();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(1800)).await;
    tokio::time::resume();
    validation::wait_for(&app, |state| !state.manual_mode.active).await;
    app.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        state.manual_mode.active,
        "routine hourly validation exited manual mode"
    );
    assert!(state.channels.iter().any(|c| c.id == 11 && c.watching));
    assert_eq!(state.inventory_status.checked_at, checked_before);
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request
                    .body_json::<serde_json::Value>()
                    .ok()
                    .is_some_and(|body| body["operationName"] == "Inventory")
            })
            .count(),
        1,
        "valid hourly checks must not refetch inventory"
    );
}

#[tokio::test]
async fn channel_search_auth_failure_reaches_the_session_owner() {
    use crate::app::commands::{ChannelQuery, DirectoryRequest};
    let server = MockServer::start().await;
    Mock::given(path("/helix/search/channels"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    let client = TwitchClient::new(Arc::new(http(&server)), &session());
    let (sender, requests) = mpsc::channel(4);
    let (complete, result) = oneshot::channel();
    sender
        .send(DirectoryRequest::Channels {
            query: ChannelQuery {
                search: "streamer".into(),
            },
            complete,
        })
        .await
        .unwrap();
    let (worker, result) = tokio::join!(session::read_directory(client, requests), result);
    assert_eq!(worker, Err(TwitchError::Unauthorized));
    assert_eq!(result.unwrap(), Err(TwitchError::Unauthorized));
    assert!(sender.is_closed());
}
