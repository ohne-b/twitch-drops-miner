use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use unicode_casefold::UnicodeCaseFold;

use crate::{
    domain::ChannelIdentity,
    twitch::channels::{MAX_CHANNELS, channel_login},
};

pub fn fold(value: &str) -> String {
    value.case_fold().collect()
}

pub fn normalize_names(values: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty() && seen.insert(fold(value)))
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameMetadata {
    pub id: String,
    pub name: String,
    pub box_art_url: String,
}

impl GameMetadata {
    pub(crate) fn valid(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 20
            && self.id.bytes().all(|b| b.is_ascii_digit())
            && self.id.parse::<u64>().is_ok_and(|id| id > 0)
            && !self.name.trim().is_empty()
            && self.name.len() <= 1024
            && !self.name.chars().any(char::is_control)
            && self.box_art_url.len() <= 2048
            && (self.box_art_url.is_empty()
                || url::Url::parse(&self.box_art_url).is_ok_and(|url| {
                    url.scheme() == "https"
                        && url.host_str() == Some("static-cdn.jtvnw.net")
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.port().is_none()
                        && url.path().starts_with("/ttv-boxart/")
                }))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Filters {
    pub game_name_search: Vec<String>,
    pub hide_selected_games: bool,
    pub show_benefit_badge: bool,
    pub show_benefit_emote: bool,
    pub show_benefit_item: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            game_name_search: vec![],
            hide_selected_games: false,
            show_benefit_badge: true,
            show_benefit_emote: true,
            show_benefit_item: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MiningMode {
    #[default]
    Drops,
    Watchtime,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MiningPriorityMode {
    #[default]
    Manual,
    ShortEvents,
    EndingSoonest,
    Smart,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RewardTarget {
    pub campaign_id: String,
    pub drop_id: String,
}

impl RewardTarget {
    pub(crate) fn valid_ids(campaign_id: &str, drop_id: &str) -> bool {
        [campaign_id, drop_id].into_iter().all(|id| {
            !id.trim().is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control)
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProgressTimeFormat {
    #[default]
    Minutes,
    HoursMinutes,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub mining_mode: MiningMode,
    /// Process-local. A round trip through Watchtime still ends a manual watch
    /// even when the worker only observes the final Drops settings.
    #[serde(skip)]
    pub(crate) mode_revision: u64,
    pub watchtime_fallback: bool,
    pub streamers_to_watch: Vec<ChannelIdentity>,
    pub games_to_watch: Vec<String>,
    pub game_metadata: Vec<GameMetadata>,
    pub mining_paused: bool,
    /// A quick pause and resume can reach the worker as a single settings update.
    #[serde(skip)]
    pub(crate) pause_revision: u64,
    pub auto_claim_drops: bool,
    pub skip_insufficient_time: bool,
    pub show_progress_percentage: bool,
    pub show_progress_time: bool,
    pub show_progress_countdown: bool,
    pub progress_time_format: ProgressTimeFormat,
    pub mining_priority_mode: MiningPriorityMode,
    pub reward_target: Option<RewardTarget>,
    pub auto_mine_badges: bool,
    pub auto_mine_emotes: bool,
    pub drop_name_blacklist: Vec<String>,
    pub inventory_filters: Filters,
    pub inventory_list_view: bool,
    pub mining_benefits: BTreeMap<String, bool>,
    pub proxy: String,
    pub connection_quality: u8,
    pub minimum_refresh_interval_minutes: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mining_mode: MiningMode::default(),
            mode_revision: 0,
            watchtime_fallback: true,
            streamers_to_watch: vec![],
            games_to_watch: vec![],
            game_metadata: vec![],
            mining_paused: false,
            pause_revision: 0,
            auto_claim_drops: true,
            skip_insufficient_time: false,
            show_progress_percentage: false,
            show_progress_time: true,
            show_progress_countdown: false,
            progress_time_format: ProgressTimeFormat::Minutes,
            mining_priority_mode: MiningPriorityMode::Manual,
            reward_target: None,
            auto_mine_badges: false,
            auto_mine_emotes: false,
            drop_name_blacklist: vec![],
            inventory_filters: Filters::default(),
            inventory_list_view: false,
            mining_benefits: ["BADGE", "DIRECT_ENTITLEMENT", "EMOTE", "UNKNOWN"]
                .into_iter()
                .map(|kind| (kind.to_owned(), true))
                .collect(),
            proxy: String::new(),
            connection_quality: 3,
            minimum_refresh_interval_minutes: 30,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid_settings")]
pub struct InvalidSettings;

impl Settings {
    pub fn watchtime(&self) -> bool {
        self.mining_mode == MiningMode::Watchtime
    }

    /// Saved streamers available to the current mining mode.
    pub fn saved_streamers(&self) -> &[ChannelIdentity] {
        if self.watchtime() || self.watchtime_fallback {
            &self.streamers_to_watch
        } else {
            &[]
        }
    }

    pub(crate) fn has_mining_selection(&self) -> bool {
        !self.games_to_watch.is_empty() || self.auto_mine_badges || self.auto_mine_emotes
    }

    pub fn from_saved(mut value: Value) -> Result<Self, InvalidSettings> {
        // Early builds stored the fallback as a separate mode.
        if value["mining_mode"] == "hybrid" {
            value["mining_mode"] = "drops".into();
        }
        let mut result: Self = serde_json::from_value(value).map_err(|_| InvalidSettings)?;
        result.connection_quality = result.connection_quality.clamp(1, 6);
        result.normalize()?;
        Ok(result)
    }

    fn normalize(&mut self) -> Result<(), InvalidSettings> {
        if self.streamers_to_watch.len() > MAX_CHANNELS {
            return Err(InvalidSettings);
        }
        let mut ids = HashSet::new();
        let mut logins = HashSet::new();
        for streamer in &mut self.streamers_to_watch {
            // Only persist directory identities, never avatars, status or arbitrary URLs.
            streamer.login.make_ascii_lowercase();
            if streamer.id == 0
                || streamer.id > (1 << 53) - 1
                || channel_login(&streamer.login).as_ref() != Some(&streamer.login)
                || streamer.name.trim().is_empty()
                || streamer.name.len() > 256
                || streamer.name.chars().any(char::is_control)
                || !ids.insert(streamer.id)
                || !logins.insert(&streamer.login)
            {
                return Err(InvalidSettings);
            }
        }
        self.games_to_watch = normalize_names(&self.games_to_watch);
        self.drop_name_blacklist = normalize_names(&self.drop_name_blacklist);
        self.inventory_filters.game_name_search =
            normalize_names(&self.inventory_filters.game_name_search);
        self.proxy = self.proxy.trim().to_owned();
        if !(1..=6).contains(&self.connection_quality)
            || !(1..=1440).contains(&self.minimum_refresh_interval_minutes)
            || self.reward_target.as_ref().is_some_and(|target| {
                !RewardTarget::valid_ids(&target.campaign_id, &target.drop_id)
            })
            || self.games_to_watch.len() > 1000
            || self.drop_name_blacklist.len() > 1000
            || self
                .games_to_watch
                .iter()
                .chain(&self.drop_name_blacklist)
                .any(|name| name.len() > 1024)
            || self.proxy.len() > 4096
            || self.game_metadata.len() > 1000
            || self.game_metadata.iter().any(|game| !game.valid())
        {
            return Err(InvalidSettings);
        }
        let selected: HashSet<_> = self.games_to_watch.iter().map(|name| fold(name)).collect();
        let mut seen = HashSet::new();
        self.game_metadata.retain(|game| {
            let key = fold(&game.name);
            selected.contains(&key) && seen.insert(key)
        });
        validate_proxy(&self.proxy)?;
        self.mining_benefits.retain(|key, _| {
            matches!(
                key.as_str(),
                "BADGE" | "DIRECT_ENTITLEMENT" | "EMOTE" | "UNKNOWN"
            )
        });
        for (kind, enabled) in Self::default().mining_benefits {
            self.mining_benefits.entry(kind).or_insert(enabled);
        }
        Ok(())
    }

    pub fn patched(&self, patch: &Value) -> Result<Self, InvalidSettings> {
        let updates = patch.as_object().ok_or(InvalidSettings)?;
        let mut current = serde_json::to_value(self).map_err(|_| InvalidSettings)?;
        for (key, value) in updates {
            if current.get(key).is_none() || (value.is_null() && key != "reward_target") {
                continue;
            }
            if matches!(key.as_str(), "inventory_filters" | "mining_benefits") {
                let fields = value.as_object().ok_or(InvalidSettings)?;
                let target = current[key].as_object_mut().ok_or(InvalidSettings)?;
                for (name, value) in fields {
                    if target.contains_key(name) {
                        target.insert(name.clone(), value.clone());
                    }
                }
            } else {
                current[key] = value.clone();
            }
        }
        let mut result: Self = serde_json::from_value(current).map_err(|_| InvalidSettings)?;
        result.normalize()?;
        result.mode_revision = self
            .mode_revision
            .wrapping_add(u64::from(result.mining_mode != self.mining_mode));
        result.pause_revision = self
            .pause_revision
            .wrapping_add(u64::from(result.mining_paused != self.mining_paused));
        Ok(result)
    }

    pub fn selected(&self, name: &str) -> bool {
        let name = fold(name);
        self.games_to_watch.iter().any(|game| fold(game) == name)
    }

    pub fn game_priority(&self, name: Option<&str>) -> usize {
        name.and_then(|name| {
            let name = fold(name);
            self.games_to_watch
                .iter()
                .position(|game| fold(game) == name)
        })
        .unwrap_or(usize::MAX)
    }
}

pub fn validate_proxy(proxy: &str) -> Result<(), InvalidSettings> {
    if proxy.is_empty() {
        return Ok(());
    }
    let url = url::Url::parse(proxy).map_err(|_| InvalidSettings)?;
    if !matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h")
        || url.host_str().is_none()
        || url.port_or_known_default().is_none() && !url.scheme().starts_with("socks")
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(InvalidSettings);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_defaults_to_watchtime_fallback_and_preserves_both_saved_orders() {
        let old = Settings::from_saved(json!({"games_to_watch":["Rust","Other"]})).unwrap();
        assert_eq!(Settings::default().mining_mode, MiningMode::Drops);
        assert_eq!(old.mining_mode, MiningMode::Drops);
        assert!(old.streamers_to_watch.is_empty());
        let next = old
            .patched(&json!({"mining_mode":"watchtime", "streamers_to_watch":[
                {"id":9,"login":"NorthWind","name":"Northwind"},
                {"id":1,"login":"harbor","name":"Harbor"}
            ]}))
            .unwrap();
        let saved = Settings::from_saved(serde_json::to_value(&next).unwrap()).unwrap();
        assert!(saved.watchtime());
        assert_eq!(saved.streamers_to_watch[0].login, "northwind");
        assert_eq!(saved.streamers_to_watch[1].id, 1);
        let back = saved.patched(&json!({"mining_mode":"drops"})).unwrap();
        assert_eq!(back.streamers_to_watch, saved.streamers_to_watch);
        assert_eq!(back.games_to_watch, old.games_to_watch);
        let back = Settings::from_saved(serde_json::to_value(back).unwrap()).unwrap();
        assert_eq!(back.mining_mode, MiningMode::Drops);
        assert_eq!(back.saved_streamers(), saved.saved_streamers());

        let off = back.patched(&json!({"watchtime_fallback":false})).unwrap();
        assert_eq!(off.mode_revision, back.mode_revision);
        let off = Settings::from_saved(serde_json::to_value(off).unwrap()).unwrap();
        assert!(off.saved_streamers().is_empty());
        assert_eq!(off.streamers_to_watch, saved.streamers_to_watch);
        let watching = off.patched(&json!({"mining_mode":"watchtime"})).unwrap();
        assert_eq!(watching.saved_streamers(), saved.saved_streamers());
        let again = watching.patched(&json!({"mining_mode":"drops"})).unwrap();
        assert!(again.saved_streamers().is_empty());
        assert_eq!(again.games_to_watch, old.games_to_watch);
    }

    #[test]
    fn only_saved_settings_accept_the_early_hybrid_mode() {
        let settings = Settings::from_saved(json!({"mining_mode":"hybrid"})).unwrap();
        let data = serde_json::to_value(&settings).unwrap();
        assert_eq!(data["mining_mode"], "drops");
        assert_eq!(data["watchtime_fallback"], true);
        assert!(settings.patched(&json!({"mining_mode":"hybrid"})).is_err());
        assert!(
            settings
                .patched(&json!({"watchtime_fallback":"false"}))
                .is_err()
        );
    }

    #[test]
    fn watchtime_rejects_ambiguous_unbounded_or_unsafe_identities() {
        let settings = Settings::default();
        assert!(settings.patched(&json!({"mining_mode":"other"})).is_err());
        let valid = json!({"id":1,"login":"harbor","name":"Harbor"});
        for other in [
            json!({"id":1,"login":"second","name":"Second"}),
            json!({"id":2,"login":"HARBOR","name":"Second"}),
            json!({"id":0,"login":"second","name":"Second"}),
            json!({"id":1u64<<53,"login":"second","name":"Second"}),
            json!({"id":2,"login":"https://twitch.tv/second","name":"Second"}),
            json!({"id":2,"login":"bad/log","name":"Bad"}),
            json!({"id":2,"login":"second","name":" "}),
            json!({"id":2,"login":"second","name":"Bad\nName"}),
            json!({"id":2,"login":"second","name":"Second","avatar_url":"https://example.com"}),
        ] {
            assert!(
                settings
                    .patched(&json!({"streamers_to_watch":[valid,other]}))
                    .is_err()
            );
        }
        let mut list: Vec<_> = (1..=MAX_CHANNELS)
            .map(|id| json!({"id":id,"login":format!("user{id}"),"name":"User"}))
            .collect();
        assert!(
            settings
                .patched(&json!({"streamers_to_watch":list}))
                .is_ok()
        );
        list.push(json!({"id":999,"login":"extra","name":"Extra"}));
        assert!(
            settings
                .patched(&json!({"streamers_to_watch":list}))
                .is_err()
        );
    }

    #[test]
    fn game_metadata_is_optional_bounded_and_kept_only_for_selected_names() {
        let metadata = json!({"id":"33214", "name":"Fortnite", "box_art_url":"https://static-cdn.jtvnw.net/ttv-boxart/33214-{width}x{height}.jpg"});
        let original = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(original.game_metadata.is_empty());
        let saved = original.patched(&json!({"games_to_watch":["fortnite"], "game_metadata":[metadata.clone(), metadata.clone()]})).unwrap();
        let restored = Settings::from_saved(serde_json::to_value(&saved).unwrap()).unwrap();
        assert_eq!(restored.game_metadata.len(), 1);
        assert_eq!(restored.game_metadata[0].name, "Fortnite");
        let unicode = original.patched(&json!({"games_to_watch":["STRASSE"], "game_metadata":[{"id":"1", "name":"Straße", "box_art_url":""}]})).unwrap();
        let mut view = crate::dto::SettingsView {
            values: unicode,
            ..Default::default()
        };
        view.refresh_game_keys();
        assert_eq!(view.game_keys["Straße"], view.game_keys["STRASSE"]);
        assert!(original.patched(&json!({"games_to_watch": (0..1001).map(|n| format!("Game {n}")).collect::<Vec<_>>(), "game_metadata":[metadata.clone()]})).is_err());
        assert!(
            restored
                .patched(&json!({"games_to_watch":[]}))
                .unwrap()
                .game_metadata
                .is_empty()
        );
        for (field, value) in [
            ("id", "0"),
            ("id", "invalid"),
            ("name", "bad\nname"),
            ("box_art_url", "https://other.example/ttv-boxart/game.jpg"),
            (
                "box_art_url",
                "https://user:secret@static-cdn.jtvnw.net/ttv-boxart/game.jpg",
            ),
        ] {
            let mut invalid = metadata.clone();
            invalid[field] = value.into();
            assert!(
                original
                    .patched(&json!({"game_metadata":[invalid]}))
                    .is_err()
            );
        }
    }
    use serde_json::json;

    #[test]
    fn auto_claim_defaults_on_and_preserves_a_saved_opt_out() {
        let original = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(original.auto_claim_drops);
        let disabled = original
            .patched(&json!({"auto_claim_drops":false}))
            .unwrap();
        let updated = disabled.patched(&json!({"mining_paused":true})).unwrap();
        let restored = Settings::from_saved(serde_json::to_value(updated).unwrap()).unwrap();
        assert!(!restored.auto_claim_drops);
        assert!(restored.mining_paused);
        assert_eq!(restored.games_to_watch, original.games_to_watch);
        assert!(
            restored
                .patched(&json!({"auto_claim_drops":true}))
                .unwrap()
                .auto_claim_drops
        );
        for invalid in [json!("false"), json!(0), json!([])] {
            assert!(
                original
                    .patched(&json!({"auto_claim_drops":invalid}))
                    .is_err()
            );
            assert!(Settings::from_saved(json!({"auto_claim_drops":invalid})).is_err());
        }
    }

    #[test]
    fn pause_defaults_off_and_survives_settings_updates_and_reload() {
        let original = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(!original.mining_paused);
        let paused = original.patched(&json!({"mining_paused":true})).unwrap();
        let updated = paused.patched(&json!({"connection_quality":4})).unwrap();
        assert_eq!(updated.pause_revision, 1);
        let saved = serde_json::to_value(updated).unwrap();
        assert!(saved.get("pause_revision").is_none());
        let restored = Settings::from_saved(saved).unwrap();
        assert_eq!(restored.pause_revision, 0);
        assert!(restored.mining_paused);
        assert_eq!(restored.games_to_watch, original.games_to_watch);
        assert!(
            !restored
                .patched(&json!({"mining_paused":false}))
                .unwrap()
                .mining_paused
        );
        assert!(original.patched(&json!({"mining_paused":"true"})).is_err());
    }

    #[test]
    fn connection_quality_defaults_to_three_and_preserves_saved_values() {
        assert_eq!(Settings::default().connection_quality, 3);
        assert_eq!(
            Settings::from_saved(json!({})).unwrap().connection_quality,
            3
        );
        for quality in 1..=6 {
            let settings = Settings::from_saved(json!({"connection_quality": quality})).unwrap();
            assert_eq!(settings.connection_quality, quality);
        }
    }

    #[test]
    fn reward_target_is_optional_bounded_and_replaced_as_a_pair() {
        let saved = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(saved.reward_target.is_none());
        let target = json!({"campaign_id":"campaign", "drop_id":"reward"});
        let updated = saved.patched(&json!({"reward_target":target})).unwrap();
        let restored = Settings::from_saved(serde_json::to_value(&updated).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&restored.reward_target).unwrap(),
            target
        );
        assert!(restored.patched(&json!({"reward_target":null})).unwrap() == saved);
        for invalid in [
            json!({"drop_id":"other"}),
            json!({"campaign_id":" ", "drop_id":"other"}),
            json!({"campaign_id":"first", "drop_id":"a".repeat(1025)}),
            json!({"campaign_id":"first", "drop_id":"line\nbreak"}),
        ] {
            assert!(restored.patched(&json!({"reward_target":invalid})).is_err());
        }
    }

    #[test]
    fn mining_priority_defaults_round_trips_and_rejects_unknown_modes() {
        let original = Settings::from_saved(json!({"games_to_watch":["Rust", "Other"]})).unwrap();
        assert_eq!(
            serde_json::to_value(&original).unwrap()["mining_priority_mode"],
            "manual"
        );
        for mode in ["manual", "short_events", "ending_soonest", "smart"] {
            let updated = original
                .patched(&json!({"mining_priority_mode":mode}))
                .unwrap();
            let encoded = serde_json::to_value(&updated).unwrap();
            assert_eq!(encoded["mining_priority_mode"], mode);
            assert_eq!(updated.games_to_watch, original.games_to_watch);
            assert!(Settings::from_saved(encoded).unwrap() == updated);
            assert!(
                updated
                    .patched(&json!({"auto_mine_badges":true}))
                    .unwrap()
                    .games_to_watch
                    == original.games_to_watch
            );
        }
        for invalid in [json!("fastest"), json!(true), json!(1)] {
            assert!(
                original
                    .patched(&json!({"mining_priority_mode":invalid}))
                    .is_err()
            );
            assert!(Settings::from_saved(json!({"mining_priority_mode":invalid})).is_err());
        }
    }

    #[test]
    fn old_settings_default_automatic_types_off_and_patches_preserve_them() {
        let settings = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(!settings.auto_mine_badges && !settings.auto_mine_emotes);
        let settings = settings.patched(&json!({"auto_mine_emotes":true})).unwrap();
        let settings = settings.patched(&json!({"auto_mine_badges":true})).unwrap();
        assert!(settings.auto_mine_badges && settings.auto_mine_emotes);
        assert_eq!(settings.games_to_watch, ["Rust"]);
        let restored = Settings::from_saved(serde_json::to_value(&settings).unwrap()).unwrap();
        assert!(restored == settings);
        assert!(
            settings
                .patched(&json!({"auto_mine_badges":"true"}))
                .is_err()
        );
    }

    #[test]
    fn hide_selected_games_defaults_off_and_preserves_explicit_choices() {
        assert!(!Settings::default().inventory_filters.hide_selected_games);
        let old = Settings::from_saved(json!({"games_to_watch":["Rust"],
            "inventory_filters":{"show_benefit_emote":false}}))
        .unwrap();
        assert!(!old.inventory_filters.hide_selected_games);
        assert!(!old.inventory_filters.show_benefit_emote);
        for enabled in [true, false] {
            let saved = old
                .patched(&json!({"inventory_filters":{"hide_selected_games":enabled}}))
                .unwrap();
            let restored = Settings::from_saved(serde_json::to_value(&saved).unwrap()).unwrap();
            assert_eq!(restored.inventory_filters.hide_selected_games, enabled);
            assert!(!restored.inventory_filters.show_benefit_emote);
            assert_eq!(restored.games_to_watch, ["Rust"]);
        }
        assert!(
            old.patched(&json!({"inventory_filters":{"hide_selected_games":"true"}}))
                .is_err()
        );
    }

    #[test]
    fn progress_percentage_defaults_off_and_survives_settings_updates() {
        let old = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert!(!old.show_progress_percentage);
        let enabled = old
            .patched(&json!({"show_progress_percentage":true}))
            .unwrap();
        let updated = enabled.patched(&json!({"mining_paused":true})).unwrap();
        let restored = Settings::from_saved(serde_json::to_value(&updated).unwrap()).unwrap();
        assert!(restored.show_progress_percentage);
        assert!(restored.mining_paused);
        assert_eq!(restored.games_to_watch, ["Rust"]);
        assert!(
            !restored
                .patched(&json!({"show_progress_percentage":false}))
                .unwrap()
                .show_progress_percentage
        );
        assert!(
            old.patched(&json!({"show_progress_percentage":"true"}))
                .is_err()
        );
    }

    #[test]
    fn progress_display_options_migrate_and_round_trip_independently() {
        let old = Settings::from_saved(json!({"show_progress_percentage":true})).unwrap();
        assert!(old.show_progress_time);
        assert!(!old.show_progress_countdown);
        assert!(old.show_progress_percentage);
        for percentage in [false, true] {
            for time in [false, true] {
                for countdown in [false, true] {
                    let settings = old
                        .patched(&json!({
                            "show_progress_percentage": percentage,
                            "show_progress_time": time,
                            "show_progress_countdown": countdown,
                        }))
                        .unwrap()
                        .patched(&json!({"mining_paused":true}))
                        .unwrap();
                    let restored =
                        Settings::from_saved(serde_json::to_value(settings).unwrap()).unwrap();
                    assert_eq!(restored.show_progress_percentage, percentage);
                    assert_eq!(restored.show_progress_time, time);
                    assert_eq!(restored.show_progress_countdown, countdown);
                }
            }
        }
        for field in ["show_progress_time", "show_progress_countdown"] {
            assert!(old.patched(&json!({field:"true"})).is_err());
            assert!(Settings::from_saved(json!({field:1})).is_err());
        }
    }

    #[test]
    fn progress_time_format_defaults_to_minutes_and_round_trips() {
        let old = Settings::from_saved(json!({"games_to_watch":["Rust"]})).unwrap();
        assert_eq!(old.progress_time_format, ProgressTimeFormat::Minutes);
        for format in [
            ProgressTimeFormat::HoursMinutes,
            ProgressTimeFormat::Minutes,
        ] {
            let saved = old
                .patched(&json!({"progress_time_format":format}))
                .unwrap()
                .patched(&json!({"show_progress_percentage":true}))
                .unwrap();
            let restored = Settings::from_saved(serde_json::to_value(&saved).unwrap()).unwrap();
            assert_eq!(restored.progress_time_format, format);
            assert!(restored.show_progress_percentage);
            assert_eq!(restored.games_to_watch, ["Rust"]);
        }
        for value in [json!("clock"), json!(true), json!(1), json!({})] {
            let invalid = json!({"progress_time_format":value});
            assert!(old.patched(&invalid).is_err());
            assert!(Settings::from_saved(invalid).is_err());
        }
    }

    #[test]
    fn defaults_and_partial_updates_preserve_selection() {
        let settings = Settings::default()
            .patched(
                &json!({"games_to_watch": [" Rust ", "rust", "Straße", "STRASSE"],
                "drop_name_blacklist": [" coat ", "", "COAT"],
                "inventory_filters": {"show_benefit_emote": false}}),
            )
            .unwrap();
        assert_eq!(settings.games_to_watch, ["Rust", "Straße"]);
        assert_eq!(settings.drop_name_blacklist, ["coat"]);
        assert!(settings.inventory_filters.show_benefit_badge);
        assert!(!settings.inventory_filters.show_benefit_emote);
        assert!(settings.selected("STRASSE"));
        assert!(!Settings::default().selected("Rust"));
    }

    #[test]
    fn retired_filters_are_ignored_without_resetting_display_or_mining_choices() {
        let saved = json!({
            "inventory_filters_version": 2,
            "games_to_watch": ["Rust"],
            "mining_benefits": {"EMOTE": false},
            "inventory_filters": {
                "game_name_search": [" Sea of Thieves "],
                "show_active": false, "show_upcoming": false, "show_expired": true,
                "show_finished": true, "show_only_not_linked": true, "show_benefit_other": false,
                "show_benefit_badge": false, "show_benefit_emote": false,
                "hide_selected_games": true
            }
        });
        let settings = Settings::from_saved(saved).unwrap();
        let filters = &settings.inventory_filters;
        assert_eq!(filters.game_name_search, ["Sea of Thieves"]);
        assert!(filters.hide_selected_games && filters.show_benefit_item);
        assert!(!filters.show_benefit_badge && !filters.show_benefit_emote);
        assert_eq!(settings.games_to_watch, ["Rust"]);
        assert!(!settings.mining_benefits["EMOTE"]);
        let encoded = serde_json::to_value(&settings).unwrap();
        assert!(encoded.get("inventory_filters_version").is_none());
        assert_eq!(encoded["inventory_filters"].as_object().unwrap().len(), 5);
        assert!(Settings::from_saved(encoded).unwrap() == settings);
        let patched = settings
            .patched(&json!({
                "inventory_filters_version": 999,
                "inventory_filters": {"show_only_not_linked": true, "show_benefit_other": true}
            }))
            .unwrap();
        assert!(patched == settings);
    }

    #[test]
    fn invalid_patches_are_rejected_without_echoing_input() {
        for patch in [
            json!({"connection_quality": 0}),
            json!({"connection_quality": 7}),
            json!({"minimum_refresh_interval_minutes": 0}),
            json!({"games_to_watch": "Rust"}),
            json!({"proxy": "http://secret@example.invalid/path"}),
            json!({"inventory_filters": {"show_benefit_badge": "yes"}}),
        ] {
            assert_eq!(
                Settings::default()
                    .patched(&patch)
                    .err()
                    .unwrap()
                    .to_string(),
                "invalid_settings"
            );
        }
    }

    #[test]
    fn unknown_saved_fields_never_reach_serialization() {
        let settings = Settings::from_saved(json!({
            "language": "old", "dark_mode": true,
            "telegram_bot_token": "secret", "telegram_chat_id": "123",
            "games_to_watch": ["Rust"]
        }))
        .unwrap();
        let encoded = serde_json::to_string(&settings).unwrap();
        assert!(!encoded.contains("secret"));
        assert!(!encoded.contains("telegram"));
        assert!(!encoded.contains("language"));
        assert!(settings.selected("Rust"));
    }

    #[test]
    fn partial_saved_benefit_maps_merge_defaults_and_remain_editable() {
        let settings =
            Settings::from_saved(json!({"mining_benefits":{"EMOTE":false,"retired":true}}))
                .unwrap();
        assert!(!settings.mining_benefits["EMOTE"]);
        assert!(settings.mining_benefits["DIRECT_ENTITLEMENT"]);
        assert_eq!(settings.mining_benefits.len(), 4);
        let updated = settings
            .patched(&json!({"mining_benefits":{"BADGE":false}}))
            .unwrap();
        assert!(!updated.mining_benefits["BADGE"]);
        assert!(!updated.mining_benefits["EMOTE"]);
        assert!(updated.mining_benefits["UNKNOWN"]);
    }
}
