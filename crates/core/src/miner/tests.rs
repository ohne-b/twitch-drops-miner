use tokio::sync::watch;

use super::claims::claim;
use super::session::{Restarts, authenticate, reset_session};
use super::*;

use crate::{
    domain::{ChannelIdentity, Game, MAX_ESTIMATED_MINUTES},
    store::{CampaignArchive, History, HistoryFilter},
    twitch::tests::{campaign_json, gql_mock, http, session, validation},
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

mod auto_claim;
mod claims;
mod cooldowns;
mod fallback;
mod inventory;
mod lifecycle;
mod manual;
mod overlap;
mod playback;
mod progress;
mod receipts;
mod restarts;
mod selection;
mod transitions;
mod validation;
mod watching;
mod watchtime;

async fn miner(server: &MockServer) -> (tempfile::TempDir, Mining, watch::Sender<Intent>, PubSub) {
    let dir = tempfile::tempdir().unwrap();
    let (app, _commands) = App::open(dir.path().to_owned()).unwrap();
    let client = TwitchClient::new(Arc::new(http(server)), &session());
    let (intent, receiver) = watch::channel(Intent::default());
    let (events, reader) = mpsc::channel(256);
    let journal = Arc::new(Mutex::new(ClaimJournal::load(dir.path()).unwrap()));
    let pool = PubSub::start(client.clone(), events);
    let mut mining = Mining::new(app, client, journal, receiver, reader);
    mining.refresh = false;
    mining.next_refresh = Instant::now() + Duration::from_secs(1800);
    mining.campaigns =
        vec![Campaign::parse(&campaign_json("one"), &HashMap::new(), Utc::now()).unwrap()];
    mining.channels = vec![Channel {
        avatar_url: None,
        identity: ChannelIdentity {
            id: 10,
            login: "streamer".into(),
            name: "Streamer".into(),
        },
        game: Some(Game {
            id: 1,
            name: "Rust".into(),
            slug: "rust".into(),
            image_url: String::new(),
        }),
        broadcast_id: Some("stream1".into()),
        viewers: Some(100),
        drops_enabled: true,
        acl_based: false,
        beacon_url: None,
    }];
    mining.channels_loaded = true;
    (dir, mining, intent, pool)
}
async fn select(mining: &mut Mining) -> Settings {
    let settings = Settings {
        games_to_watch: vec!["Rust".into()],
        ..Settings::default()
    };
    *mining.app.settings.write().await = settings.clone();
    mining.reselect(&settings).await;
    settings
}
async fn finish_job(mining: &mut Mining, pool: &PubSub) {
    let completed = tokio::time::timeout(Duration::from_secs(5), mining.jobs.join_next())
        .await
        .unwrap()
        .unwrap();
    mining.finish_job(completed, pool).await.unwrap();
}

async fn requests_to(server: &MockServer, matches: impl Fn(&wiremock::Request) -> bool) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| matches(request))
        .count()
}

async fn skip(duration: Duration) {
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::pause();
    tokio::time::advance(duration).await;
    tokio::time::resume();
}
