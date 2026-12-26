use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use serde::Serialize;
use socketioxide::{SocketIo, extract::SocketRef};
use tokio::sync::Notify;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::app::Application;
use crate::auth::{SESSION_SECONDS, WebAuth, token_from_headers, unix_now};

use super::{App, Command};

#[derive(Clone)]
enum Feed {
    Overview,
    Account(Arc<Application>),
    Legacy(Arc<Application>),
}

impl Feed {
    fn snapshot_event(&self) -> &'static str {
        match self {
            Self::Overview => "accounts",
            Self::Account(_) => "state_snapshot",
            Self::Legacy(_) => "initial_state",
        }
    }

    fn account(&self) -> Option<Arc<Application>> {
        match self {
            Self::Overview => None,
            Self::Account(app) | Self::Legacy(app) => Some(app.clone()),
        }
    }
}

#[derive(Clone)]
struct SocketSession {
    feed: Feed,
    token: String,
    cancelled: CancellationToken,
    resync: Arc<Notify>,
}

pub struct SocketHub {
    pub io: OnceLock<SocketIo>,
    auth: Arc<WebAuth>,
    tasks: TaskTracker,
}

impl SocketHub {
    pub fn new(auth: Arc<WebAuth>) -> Self {
        Self {
            io: OnceLock::new(),
            auth,
            tasks: TaskTracker::new(),
        }
    }

    pub fn attach(app: &Arc<App>, io: SocketIo) {
        let weak = Arc::downgrade(app);
        io.ns("/", async move |socket: SocketRef| {
            if let Some(app) = weak.upgrade() {
                app.sockets.connected(socket, &app).await;
            } else {
                let _ = socket.disconnect();
            }
        });
        assert!(
            app.sockets.io.set(io).is_ok(),
            "socket server already attached"
        );
    }

    async fn connected(&self, socket: SocketRef, app: &Arc<App>) {
        let query = socket.req_parts().uri.query().unwrap_or_default();
        let mut account_id = None;
        let mut protocol = None;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "account" if account_id.is_none() => account_id = Some(value),
                "protocol" if protocol.is_none() => protocol = Some(value),
                _ => {}
            }
        }
        if account_id.as_deref() == Some("overview") {
            self.connected_overview(socket, app).await;
            return;
        }
        let Ok(account) = app.accounts.resolve_account(account_id.as_deref()).await else {
            let _ = socket.disconnect();
            return;
        };
        if protocol.as_deref().is_some_and(|value| value != "2") {
            let _ = socket.emit("protocol_mismatch", &serde_json::json!({"protocol":2}));
            let _ = socket.disconnect();
            return;
        }
        let versioned = protocol.is_some();
        let feed = if versioned {
            Feed::Account(account.clone())
        } else {
            Feed::Legacy(account.clone())
        };
        let mut changes = account.snapshot.subscribe();
        let mut notifications = account.notifications.subscribe();
        let mut previous = account.snapshot.read().await.clone();
        let Some(session) = self.open_session(&socket, app, feed, &previous).await else {
            return;
        };
        Self::register_commands(&socket, app);
        let weak = Arc::downgrade(app);
        self.tasks.spawn(async move {
            loop {
                let force = tokio::select! {
                    biased;
                    _ = session.cancelled.cancelled() => break,
                    _ = account.shutdown.cancelled() => {
                        let _ = socket.clone().disconnect();
                        break;
                    }
                    _ = session.resync.notified() => true,
                    result = changes.changed() => {
                        if result.is_err() { break; }
                        false
                    }
                    result = notifications.recv() => {
                        let Some(app) = weak.upgrade() else { break };
                        if !app.sockets.send_notification(&socket, result).await { break; }
                        continue;
                    }
                };
                let Some(app) = weak.upgrade() else { break };
                let next = account.snapshot.read().await.clone();
                if !force && next.revision <= previous.revision {
                    continue;
                }
                let patch = (versioned && !force)
                    .then(|| crate::app::projection::StatePatch::between(&previous, &next));
                let sent = app
                    .sockets
                    .send_authorized(&socket, || {
                        if force {
                            socket.emit(session.feed.snapshot_event(), &next).is_ok()
                        } else if let Some(patch) = patch {
                            socket.emit("state_patch", &patch).is_ok()
                        } else {
                            legacy_patch(&socket, &previous, &next)
                        }
                    })
                    .await;
                if !sent {
                    break;
                }
                previous = next;
            }
        });
    }

    fn register_commands(socket: &SocketRef, app: &Arc<App>) {
        for (event, command) in [
            ("request_reload", Command::Refresh { clear_cache: false }),
            ("request_login", Command::ConfirmOAuth),
        ] {
            let weak = Arc::downgrade(app);
            socket.on(event, async move |socket: SocketRef| {
                if let Some(app) = weak.upgrade()
                    && app.sockets.authorized(&socket).await
                {
                    let Some(account) = socket
                        .extensions
                        .get::<SocketSession>()
                        .and_then(|session| session.feed.account())
                    else {
                        return;
                    };
                    if matches!(command, Command::Refresh { clear_cache: false }) {
                        let _ = account.refresh_inventory().await;
                    } else {
                        let _ = account.command(command.clone()).await;
                    }
                }
            });
        }
        let weak = Arc::downgrade(app);
        socket.on("get_wanted_items", async move |socket: SocketRef| {
            if let Some(app) = weak.upgrade() {
                let Some(account) = socket
                    .extensions
                    .get::<SocketSession>()
                    .and_then(|session| session.feed.account())
                else {
                    return;
                };
                let wanted_items = account.snapshot.read().await.wanted_items.clone();
                app.sockets
                    .send_authorized(&socket, || {
                        socket.emit("wanted_items_update", &wanted_items).is_ok()
                    })
                    .await;
            }
        });
    }

    async fn connected_overview(&self, socket: SocketRef, app: &Arc<App>) {
        let mut changes = app.accounts.subscribe();
        let mut notifications = app.accounts.notifications.subscribe();
        let initial = app.accounts.overview().await;
        let mut revision = initial.revision;
        let Some(session) = self
            .open_session(&socket, app, Feed::Overview, &initial)
            .await
        else {
            return;
        };
        let weak = Arc::downgrade(app);
        self.tasks.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = session.cancelled.cancelled() => break,
                    _ = session.resync.notified() => {},
                    result = changes.changed() => {
                        if result.is_err() { break; }
                        // Reading the initial overview can itself publish a new revision.
                        if *changes.borrow_and_update() <= revision { continue; }
                    }
                    result = notifications.recv() => {
                        let Some(app) = weak.upgrade() else { break };
                        if !app.sockets.send_notification(&socket, result).await { break; }
                        continue;
                    }
                }
                let Some(app) = weak.upgrade() else { break };
                let overview = app.accounts.overview().await;
                revision = overview.revision;
                if !app
                    .sockets
                    .send_authorized(&socket, || socket.emit("accounts", &overview).is_ok())
                    .await
                {
                    break;
                }
            }
        });
    }

    async fn open_session<T: Serialize + Sync>(
        &self,
        socket: &SocketRef,
        app: &App,
        feed: Feed,
        initial: &T,
    ) -> Option<SocketSession> {
        let token = token_from_headers(&socket.req_parts().headers);
        // Keep authorization locked through the first emission. No snapshot lock is held.
        let auth = self.auth.state.lock().await;
        let now = unix_now();
        if !auth.allowed(&token, now) {
            let _ = socket.clone().disconnect();
            return None;
        }
        let session = SocketSession {
            feed,
            token,
            cancelled: app.shutdown.child_token(),
            resync: Arc::new(Notify::new()),
        };
        socket.extensions.insert(session.clone());
        socket.on_disconnect(async |socket: SocketRef| {
            if let Some(session) = socket.extensions.remove::<SocketSession>() {
                session.cancelled.cancel();
            }
        });
        socket.on("state_resync", async |socket: SocketRef| {
            if let Some(session) = socket.extensions.get::<SocketSession>() {
                session.resync.notify_one();
            }
        });
        if socket.emit(session.feed.snapshot_event(), initial).is_err() {
            let _ = socket.clone().disconnect();
            return None;
        }
        if auth.enabled() {
            let remaining = expiry_delay(auth.expires_at(&session.token).unwrap_or(now), now);
            let expiring = socket.clone();
            self.tasks.spawn(expire_after(
                remaining,
                session.cancelled.clone(),
                move || {
                    let _ = expiring.disconnect();
                },
            ));
        }
        Some(session)
    }

    async fn send_notification(
        &self,
        socket: &SocketRef,
        result: Result<crate::app::Notification, tokio::sync::broadcast::error::RecvError>,
    ) -> bool {
        use tokio::sync::broadcast::error::RecvError;
        match result {
            Ok(event) => {
                self.send_authorized(socket, || socket.emit("notification", &event).is_ok())
                    .await
            }
            Err(RecvError::Lagged(_)) => true,
            Err(RecvError::Closed) => false,
        }
    }

    async fn send_authorized(&self, socket: &SocketRef, send: impl FnOnce() -> bool) -> bool {
        let auth = self.auth.state.lock().await;
        if Self::allowed(socket, &auth) && send() {
            return true;
        }
        let _ = socket.clone().disconnect();
        false
    }

    fn allowed(socket: &SocketRef, state: &crate::auth::AuthState) -> bool {
        socket
            .extensions
            .get::<SocketSession>()
            .is_some_and(|session| state.allowed(&session.token, unix_now()))
    }

    async fn authorized(&self, socket: &SocketRef) -> bool {
        let state = self.auth.state.lock().await;
        if Self::allowed(socket, &state) {
            true
        } else {
            let _ = socket.clone().disconnect();
            false
        }
    }

    pub async fn emit<T: Serialize + Sync>(&self, event: &str, data: &T) {
        let state = self.auth.state.lock().await;
        if let Some(io) = self.io.get() {
            for socket in io.sockets() {
                if Self::allowed(&socket, &state) {
                    if socket
                        .extensions
                        .get::<SocketSession>()
                        .is_some_and(|session| matches!(session.feed, Feed::Legacy(_)))
                        && socket.emit(event, data).is_err()
                    {
                        let _ = socket.disconnect();
                    }
                } else {
                    let _ = socket.disconnect();
                }
            }
        }
    }

    pub async fn prune(&self, all: bool) {
        let state = self.auth.state.lock().await;
        if let Some(io) = self.io.get() {
            for socket in io.sockets() {
                if all || !Self::allowed(&socket, &state) {
                    let _ = socket.disconnect();
                }
            }
        }
    }

    pub async fn close(&self) {
        self.prune(true).await;
        self.tasks.close();
        self.tasks.wait().await;
        if let Some(io) = self.io.get() {
            io.close().await;
        }
    }
}

fn legacy_patch(
    socket: &SocketRef,
    previous: &crate::dto::Snapshot,
    next: &crate::dto::Snapshot,
) -> bool {
    use serde_json::json;
    macro_rules! emit {
        ($event:expr, $value:expr) => {
            if socket.emit($event, &$value).is_err() {
                return false;
            }
        };
    }
    if previous.channels != next.channels {
        emit!("channels_batch_update", json!({"channels": next.channels}));
    }
    if previous.campaigns != next.campaigns {
        emit!(
            "inventory_batch_update",
            json!({"campaigns": next.campaigns})
        );
    }
    if previous.settings != next.settings {
        emit!("settings_updated", next.settings);
    }
    if previous.login != next.login {
        emit!("login_status", next.login);
    }
    if previous.status != next.status {
        emit!("status_update", json!({"status":next.status}));
    }
    if previous.manual_mode != next.manual_mode {
        emit!("manual_mode_update", next.manual_mode);
    }
    if previous.wanted_items != next.wanted_items {
        emit!("wanted_items_update", next.wanted_items);
    }
    if previous.inventory_status != next.inventory_status {
        emit!("inventory_status", next.inventory_status);
    }
    if previous.inventory_refresh != next.inventory_refresh {
        emit!("inventory_refresh", next.inventory_refresh);
    }
    if previous.history_clear_revision != next.history_clear_revision {
        emit!("history_cleared", json!({}));
    }
    if previous.current_drop != next.current_drop {
        if let Some(progress) = &next.current_drop {
            emit!("drop_progress", progress);
        } else {
            emit!("drop_progress_stop", json!({}));
        }
    }
    if previous.console != next.console {
        for line in next
            .console
            .iter()
            .filter(|line| !previous.console.contains(line))
        {
            emit!("console_output", json!({"message":line}));
        }
    }
    true
}

fn expiry_delay(expires_at: f64, now: f64) -> Duration {
    // A backward wall-clock adjustment must not create an unbounded live socket.
    Duration::from_secs_f64((expires_at - now).clamp(0.0, f64::from(SESSION_SECONDS)))
}

async fn expire_after(
    remaining: Duration,
    cancelled: CancellationToken,
    disconnect: impl FnOnce(),
) {
    tokio::select! {
        biased;
        _ = cancelled.cancelled()=>{},
        _ = tokio::time::sleep(remaining)=>disconnect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test(start_paused = true)]
    async fn idle_expiry_uses_remaining_lifetime_and_cleans_cancelled_timers() {
        let remaining = expiry_delay(10_000.0, 6_400.0);
        assert_eq!(remaining, Duration::from_secs(3600));
        let tracker = TaskTracker::new();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let task = tracker.spawn(expire_after(
            remaining,
            CancellationToken::new(),
            move || {
                flag.store(true, Ordering::SeqCst);
            },
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(3599)).await;
        assert!(!closed.load(Ordering::SeqCst));
        tokio::time::advance(Duration::from_secs(1)).await;
        task.await.unwrap();
        assert!(closed.load(Ordering::SeqCst));
        assert!(tracker.is_empty());
        let cancellation = CancellationToken::new();
        let task = tracker.spawn(expire_after(remaining, cancellation.clone(), || {
            panic!("cancelled session must not disconnect again")
        }));
        tokio::task::yield_now().await;
        cancellation.cancel();
        task.await.unwrap();
        assert!(tracker.is_empty());
        assert_eq!(expiry_delay(99.0, 100.0), Duration::ZERO);
        assert_eq!(
            expiry_delay(f64::MAX, 100.0),
            Duration::from_secs(u64::from(SESSION_SECONDS))
        );
    }
}
