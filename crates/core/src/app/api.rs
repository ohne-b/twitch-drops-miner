use std::{sync::Arc, time::Duration};

use chrono::{NaiveDate, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AppError, Application, Command,
    commands::{ChannelQuery, DirectoryReply, DirectoryRequest, GameQuery},
    message,
};
use crate::{config::GameMetadata, dto::SettingsView, store::HistoryFilter};

#[derive(Serialize)]
pub struct SettingsUpdate {
    pub success: bool,
    pub settings: SettingsView,
    pub instance: String,
    pub revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelSelection {
    pub channel_id: Option<u64>,
    pub channel: Option<String>,
    pub duration_minutes: Option<u32>,
}

#[derive(Deserialize, Default)]
pub struct HistoryQuery {
    pub game: Option<String>,
    pub campaign_id: Option<String>,
    pub since: Option<String>,
    pub limit: Option<usize>,
}

impl HistoryQuery {
    pub fn filter(self) -> HistoryFilter {
        let since = self.since.and_then(|s| {
            s.parse()
                .ok()
                .or_else(|| {
                    NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|d| d.and_utc())
                })
                .or_else(|| {
                    NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S")
                        .ok()
                        .map(|d| d.and_utc())
                })
        });
        HistoryFilter {
            game: self.game.filter(|s| !s.is_empty()),
            campaign_id: self.campaign_id,
            since,
            limit: self.limit.filter(|n| *n > 0).map(|n| n.min(5000)),
        }
    }
}

impl Application {
    pub async fn games(&self, query: GameQuery) -> Result<Vec<GameMetadata>, AppError> {
        if !query.valid() {
            return Err(AppError::InvalidRequest);
        }
        self.query_directory(|complete| DirectoryRequest::Games { query, complete })
            .await
    }

    pub async fn search_channels(
        &self,
        query: ChannelQuery,
    ) -> Result<Vec<crate::dto::ChannelSearchResult>, AppError> {
        if !query.valid() {
            return Err(AppError::InvalidRequest);
        }
        self.query_directory(|complete| DirectoryRequest::Channels { query, complete })
            .await
    }

    async fn query_directory<T>(
        &self,
        request: impl FnOnce(DirectoryReply<T>) -> DirectoryRequest,
    ) -> Result<Vec<T>, AppError> {
        let sender = self
            .directory_queries
            .read()
            .await
            .clone()
            .ok_or(AppError::Unavailable)?;
        let (complete, result) = tokio::sync::oneshot::channel();
        sender
            .try_send(request(complete))
            .map_err(|_| AppError::Unavailable)?;
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(AppError::ShuttingDown),
            result = tokio::time::timeout(Duration::from_secs(12), result) => match result {
                Ok(Ok(Ok(items))) => Ok(items),
                _ => Err(AppError::Unavailable),
            }
        }
    }

    pub async fn update_settings(
        self: &Arc<Self>,
        patch: Value,
    ) -> Result<SettingsUpdate, AppError> {
        let permit = self
            .settings_slot
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Unavailable)?;
        let owned = self.clone();
        // Accepted writes outlive their caller; shutdown drains them before releasing storage.
        self.writes
            .spawn(async move {
                if owned.shutdown.is_cancelled() {
                    return Err(AppError::ShuttingDown);
                }
                let result = owned
                    .change_settings(|current| {
                        if owned.accounts.get().is_some() {
                            let connection = serde_json::to_value(
                                crate::accounts::Connection::from_settings(&current.values),
                            )
                            .map_err(|_| AppError::InvalidSettings)?;
                            if [
                                "proxy",
                                "connection_quality",
                                "minimum_refresh_interval_minutes",
                            ]
                            .iter()
                            .any(|key| {
                                patch.get(*key).is_some_and(|value| {
                                    !value.is_null() && value != &connection[*key]
                                })
                            }) {
                                return Err(AppError::InvalidSettings);
                            }
                        }
                        if patch.get("revision").is_some_and(|v| {
                            !v.is_null() && v.as_str() != Some(current.revision.as_str())
                        }) {
                            return Err(AppError::SettingsConflict);
                        }
                        current
                            .values
                            .patched(&patch)
                            .map_err(|_| AppError::InvalidSettings)
                    })
                    .await;
                // Reconfiguration can itself append a selected game.
                drop(permit);
                if result.is_ok() {
                    owned.command(Command::SettingsChanged).await?;
                }
                result
            })
            .await
            .map_err(|_| AppError::Unavailable)?
    }

    pub async fn select_channel(&self, selection: ChannelSelection) -> Result<(), AppError> {
        if self.snapshot.read().await.login.user_id.is_none() {
            return Err(AppError::LoginRequired);
        }
        let mode_revision = {
            let settings = self.settings.read().await;
            if settings.watchtime() {
                return Err(AppError::InvalidRequest);
            }
            settings.mode_revision
        };
        if selection
            .duration_minutes
            .is_some_and(|m| !(1..=1440).contains(&m))
        {
            return Err(AppError::InvalidManualDuration);
        }
        let duration = selection
            .duration_minutes
            .map(|m| Duration::from_secs(u64::from(m) * 60));
        if selection.channel.is_some() == selection.channel_id.is_some() {
            return Err(AppError::InvalidRequest);
        }
        if let Some(channel) = selection.channel {
            let login =
                crate::twitch::channels::channel_login(&channel).ok_or(AppError::InvalidChannel)?;
            return self
                .command(Command::MineChannel(login, duration, mode_revision))
                .await;
        }
        let channel_id = selection.channel_id.ok_or(AppError::InvalidRequest)?;
        if !self
            .snapshot
            .read()
            .await
            .channels
            .iter()
            .any(|c| c.id == channel_id && !c.watchtime_only)
        {
            return Err(AppError::ChannelNotFound);
        }
        self.command(Command::SelectChannel(channel_id, duration, mode_revision))
            .await
    }

    pub async fn history(&self, query: HistoryQuery) -> Value {
        let history = self.history.lock().await;
        let state = self.snapshot.read().await;
        json!({"total":history.total(),"entries":history.entries(&query.filter()),"instance":state.instance,"revision":state.history_revision,"clear_revision":state.history_clear_revision})
    }

    pub fn has_pending_writes(&self) -> bool {
        !self.writes.is_empty()
    }

    pub async fn verify_proxy(&self, proxy: &str) -> Result<Value, AppError> {
        crate::config::validate_proxy(proxy).map_err(|_| AppError::InvalidRequest)?;
        if proxy.is_empty() {
            return Ok(json!({"success":false,"message":message("gui.backend.proxy_empty",&[])}));
        }
        let started = std::time::Instant::now();
        let client = reqwest::Client::builder()
            .no_proxy()
            .proxy(reqwest::Proxy::all(proxy).map_err(|_| AppError::InvalidRequest)?)
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| AppError::Unavailable)?;
        let shutdown = self.process_cancel();
        let response = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return Err(AppError::ShuttingDown),
            response = client.get("https://www.twitch.tv").send() => response,
        };
        Ok(match response {
            Ok(response) if response.status().as_u16() < 500 => {
                json!({"success":true,"latency":started.elapsed().as_millis(),"message":message("gui.backend.proxy_connected",&[])})
            }
            _ => json!({"success":false,"message":message("gui.backend.proxy_failed",&[])}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn watchtime_switch_clears_the_old_watch_and_rejects_stale_manual_actions() {
        let directory = tempfile::tempdir().unwrap();
        let (app, _commands) = Application::open(directory.path().into()).unwrap();
        {
            let mut state = app.snapshot.write().await;
            state.login.user_id = Some(42);
            state.mining.channel_id = Some(1);
            state.channels.push(crate::dto::ChannelView {
                id: 1,
                watching: true,
                ..Default::default()
            });
            state.manual_mode.active = true;
            let campaign = crate::domain::Campaign::parse(
                &crate::twitch::tests::campaign_json("one"),
                &Default::default(),
                chrono::Utc::now(),
            )
            .unwrap();
            state.current_drop = Some(campaign.progress(&campaign.drops[0]));
        }
        let saved = app.change_settings(|current| current.values.patched(&json!({
            "mining_mode":"watchtime","streamers_to_watch":[{"id":2,"login":"harbor","name":"Harbor"}]
        })).map_err(|_| AppError::InvalidSettings)).await.unwrap();
        {
            let state = app.snapshot.read().await;
            assert_eq!(saved.instance, state.instance);
            assert_eq!(saved.revision, state.revision);
            assert_eq!(saved.settings.revision, state.settings.revision);
            assert!(state.channels.is_empty());
            assert!(state.current_drop.is_none());
            assert!(state.mining.channel_id.is_none());
            assert!(!state.manual_mode.active);
        }
        assert!(matches!(
            app.select_channel(ChannelSelection {
                channel_id: None,
                channel: Some("other".into()),
                duration_minutes: None,
            })
            .await,
            Err(AppError::InvalidRequest)
        ));
        assert!(matches!(
            app.update_settings(json!({"revision":"old","mining_mode":"drops"}))
                .await,
            Err(AppError::SettingsConflict)
        ));
        assert_eq!(
            serde_json::to_value(app.data.settings().unwrap()).unwrap(),
            serde_json::to_value(saved.settings.values).unwrap()
        );
    }

    #[tokio::test]
    async fn game_queries_validate_and_use_the_owned_network_queue() {
        let directory = tempfile::tempdir().unwrap();
        let (app, _commands) = Application::open(directory.path().into()).unwrap();
        assert!(matches!(
            app.games(GameQuery::Search("".into())).await,
            Err(AppError::InvalidRequest)
        ));
        assert!(matches!(
            app.games(GameQuery::Search("Rust".into())).await,
            Err(AppError::Unavailable)
        ));
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        *app.directory_queries.write().await = Some(sender);
        let reply = async {
            let DirectoryRequest::Games { query, complete } = receiver.recv().await.unwrap() else {
                panic!("unexpected directory request")
            };
            assert!(matches!(query, GameQuery::Search(ref name) if name == "Rust"));
            complete.send(Ok(vec![])).unwrap();
        };
        let (result, _) = tokio::join!(app.games(GameQuery::Search("Rust".into())), reply);
        assert!(result.unwrap().is_empty());
    }
    #[tokio::test]
    async fn channel_search_uses_the_owned_queue_and_cancels_when_caller_leaves() {
        let directory = tempfile::tempdir().unwrap();
        let (app, _commands) = Application::open(directory.path().into()).unwrap();
        assert!(matches!(
            app.search_channels(ChannelQuery { search: " ".into() })
                .await,
            Err(AppError::InvalidRequest)
        ));
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        *app.directory_queries.write().await = Some(sender);
        let caller = app.clone();
        let read = tokio::spawn(async move {
            caller
                .search_channels(ChannelQuery {
                    search: "streamer".into(),
                })
                .await
        });
        let DirectoryRequest::Channels {
            query,
            mut complete,
        } = receiver.recv().await.unwrap()
        else {
            panic!("unexpected directory request")
        };
        assert_eq!(query.search, "streamer");
        read.abort();
        let _ = read.await;
        tokio::time::timeout(Duration::from_secs(1), complete.closed())
            .await
            .unwrap();
    }
}
