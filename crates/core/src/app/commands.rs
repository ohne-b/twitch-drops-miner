use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameQuery {
    Search(String),
    Names(Vec<String>),
}

impl GameQuery {
    pub fn valid(&self) -> bool {
        let valid_name = |name: &str| {
            !name.trim().is_empty() && name.len() <= 1024 && !name.chars().any(char::is_control)
        };
        match self {
            Self::Search(query) => valid_name(query) && query.len() <= 100,
            Self::Names(names) => {
                !names.is_empty()
                    && names.len() <= 100
                    && names.iter().all(|name| valid_name(name))
                    && names.iter().map(String::len).sum::<usize>() <= 4000
            }
        }
    }
}

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelQuery {
    pub search: String,
}

impl ChannelQuery {
    pub fn valid(&self) -> bool {
        !self.search.trim().is_empty()
            && self.search.len() <= 100
            && !self.search.chars().any(char::is_control)
    }
}

pub(super) type DirectoryReply<T> = oneshot::Sender<Result<Vec<T>, crate::twitch::TwitchError>>;

pub enum DirectoryRequest {
    Games {
        query: GameQuery,
        complete: DirectoryReply<crate::config::GameMetadata>,
    },
    Channels {
        query: ChannelQuery,
        complete: DirectoryReply<crate::dto::ChannelSearchResult>,
    },
}

#[derive(Clone, Debug)]
pub enum Command {
    Refresh { clear_cache: bool },
    SettingsChanged,
    SelectChannel(u64, Option<Duration>, u64),
    MineChannel(String, Option<Duration>, u64),
    ExitManual,
    ConfirmOAuth,
    Logout,
    Shutdown,
}

pub struct CommandRequest {
    pub command: Command,
    pub complete: oneshot::Sender<Result<(), String>>,
}

#[derive(Debug, thiserror::Error)]
#[error("{}", self.code())]
pub enum AppError {
    Account(#[from] crate::accounts::Error),
    Telegram(#[from] crate::notifications::Error),
    InvalidRequest,
    InvalidManualDuration,
    InvalidChannel,
    ChannelNotFound,
    ShuttingDown,
    Unavailable,
    LoginRequired,
    SettingsConflict,
    InvalidSettings,
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Account(error) => error.code(),
            Self::Telegram(error) => error.code(),
            Self::InvalidRequest => "invalid_request",
            Self::InvalidManualDuration => "invalid_manual_duration",
            Self::InvalidChannel => "invalid_channel",
            Self::ChannelNotFound => "channel_not_found",
            Self::ShuttingDown => "shutting_down",
            Self::Unavailable => "request_failed",
            Self::LoginRequired => "twitch_login_required",
            Self::SettingsConflict => "settings_conflict",
            Self::InvalidSettings => "invalid_settings",
        }
    }

    /// The dashboard handles the same status and safe detail through HTTP and native IPC.
    pub fn status(&self) -> http::StatusCode {
        use http::StatusCode;
        match self {
            Self::Account(crate::accounts::Error::NotFound) | Self::ChannelNotFound => {
                StatusCode::NOT_FOUND
            }
            Self::Account(_)
            | Self::Telegram(crate::notifications::Error::Conflict)
            | Self::ShuttingDown
            | Self::LoginRequired
            | Self::SettingsConflict => StatusCode::CONFLICT,
            Self::Telegram(_)
            | Self::InvalidRequest
            | Self::InvalidManualDuration
            | Self::InvalidChannel
            | Self::InvalidSettings => StatusCode::BAD_REQUEST,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accounts, notifications};

    #[test]
    fn dashboard_errors_preserve_status_and_safe_detail_across_transports() {
        for (error, status, code) in [
            (
                AppError::from(accounts::Error::NotFound),
                404,
                "account_not_found",
            ),
            (accounts::Error::Required.into(), 409, "account_required"),
            (accounts::Error::Invalid.into(), 409, "invalid_request"),
            (
                notifications::Error::Conflict.into(),
                409,
                "settings_conflict",
            ),
            (notifications::Error::Token.into(), 400, "telegram_token"),
            (AppError::InvalidRequest, 400, "invalid_request"),
            (
                AppError::InvalidManualDuration,
                400,
                "invalid_manual_duration",
            ),
            (AppError::InvalidChannel, 400, "invalid_channel"),
            (AppError::ChannelNotFound, 404, "channel_not_found"),
            (AppError::ShuttingDown, 409, "shutting_down"),
            (AppError::Unavailable, 503, "request_failed"),
            (AppError::LoginRequired, 409, "twitch_login_required"),
            (AppError::SettingsConflict, 409, "settings_conflict"),
            (AppError::InvalidSettings, 400, "invalid_settings"),
        ] {
            assert_eq!(error.status().as_u16(), status);
            assert_eq!(error.code(), code);
            assert_eq!(error.to_string(), code);
        }
    }
}
