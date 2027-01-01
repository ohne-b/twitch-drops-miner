use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Duration, Utc};

use crate::{
    config::fold,
    domain::{Campaign, Drop, MiningPriority},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IgnoreReason {
    Keyword(String),
    Precondition(String),
}

impl IgnoreReason {
    pub fn kind(&self) -> &str {
        match self {
            Self::Keyword(_) => "keyword",
            Self::Precondition(_) => "precondition",
        }
    }
    pub fn keyword(&self) -> Option<&str> {
        match self {
            Self::Keyword(v) => Some(v),
            _ => None,
        }
    }
    pub fn precondition(&self) -> Option<&str> {
        match self {
            Self::Precondition(v) => Some(v),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct DropPolicy {
    pub reasons: HashMap<String, IgnoreReason>,
    pub mineable: HashSet<String>,
    pub insufficient_time: HashSet<String>,
    pub needs_time_refresh: bool,
    paths: HashMap<String, WatchPath>,
    prerequisite_order: Vec<String>,
}

struct WatchPath {
    remaining: u32,
    opens: Option<DateTime<Utc>>,
}

pub struct WatchPriority {
    pub rank: MiningPriority,
    pub deadline: DateTime<Utc>,
    pub targets: Vec<String>,
}

impl DropPolicy {
    pub fn evaluate(drops: &[Drop], keywords: &[String]) -> Self {
        Self::for_targets(drops, keywords, None, false, |_, _| true)
    }

    pub fn for_targets(
        drops: &[Drop],
        keywords: &[String],
        window: Option<(&Campaign, DateTime<Utc>)>,
        skip_insufficient_time: bool,
        target: impl Fn(&Drop, &Self) -> bool,
    ) -> Self {
        let by_id: HashMap<_, _> = drops.iter().map(|d| (d.id.as_str(), d)).collect();
        let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
        for drop in drops {
            for id in &drop.prerequisites {
                dependents.entry(id).or_default().push(&drop.id);
            }
        }
        let mut result = Self::default();
        let mut ignored = VecDeque::new();
        for drop in drops.iter().filter(|d| !d.claimed) {
            let name = fold(&drop.name);
            if let Some(keyword) = keywords
                .iter()
                .find(|word| !word.is_empty() && name.contains(&fold(word)))
            {
                result
                    .reasons
                    .insert(drop.id.clone(), IgnoreReason::Keyword(keyword.clone()));
                ignored.push_back(drop.id.as_str());
            }
        }
        while let Some(id) = ignored.pop_front() {
            for &child in dependents.get(id).into_iter().flatten() {
                if !by_id[child].claimed && !result.reasons.contains_key(child) {
                    result.reasons.insert(
                        child.to_owned(),
                        IgnoreReason::Precondition(by_id[id].name.clone()),
                    );
                    ignored.push_back(child);
                }
            }
        }

        // Resolve the dependency graph without recursion. Missing prerequisites and
        // cycles stay unresolved; a claimed prerequisite always satisfies its branch.
        let mut unresolved: HashMap<&str, usize> = drops
            .iter()
            .map(|d| (d.id.as_str(), d.prerequisites.len()))
            .collect();
        let mut ready: VecDeque<&str> = drops
            .iter()
            .filter(|d| d.claimed || d.prerequisites.is_empty())
            .map(|d| d.id.as_str())
            .collect();
        while let Some(id) = ready.pop_front() {
            let drop = by_id[id];
            if result.paths.contains_key(id)
                || !drop.claimed && (!drop.watch_reward() || result.reasons.contains_key(id))
            {
                continue;
            }
            result.prerequisite_order.push(id.to_owned());
            let remaining = if drop.claimed {
                0
            } else {
                drop.remaining_minutes().saturating_add(
                    drop.prerequisites
                        .iter()
                        .filter_map(|p| result.paths.get(p).map(|path| path.remaining))
                        .max()
                        .unwrap_or(0),
                )
            };
            // Resolve timing alongside the graph. Expired or late prerequisites
            // block a boost even when the optional watch budget check is off.
            let opens = window.and_then(|(campaign, now)| {
                if drop.claimed || drop.confirmed_minutes >= drop.required_minutes {
                    return Some(now);
                }
                let start = now.max(campaign.starts_at).max(drop.starts_at);
                drop.prerequisites
                    .iter()
                    .try_fold(start, |start, id| {
                        result.paths.get(id)?.opens.map(|at| start.max(at))
                    })
                    .filter(|start| *start < drop.ends_at.min(campaign.ends_at))
            });
            result
                .paths
                .insert(id.to_owned(), WatchPath { remaining, opens });
            for child in dependents.get(id).into_iter().flatten() {
                let count = unresolved.get_mut(child).expect("known dependent");
                *count = count.saturating_sub(1);
                if *count == 0 {
                    ready.push_back(child);
                }
            }
        }
        let mut useful: Vec<&str> = drops
            .iter()
            .filter(|d| {
                !d.claimed
                    && !d.benefits.is_empty()
                    && result.paths.contains_key(&d.id)
                    && target(d, &result)
            })
            .map(|d| d.id.as_str())
            .collect();
        if skip_insufficient_time && let Some((campaign, now)) = window {
            result.check_time(campaign, now, &by_id, &useful);
            useful.retain(|id| !result.insufficient_time.contains(*id));
        }
        while let Some(id) = useful.pop() {
            let drop = by_id[id];
            if drop.claimed || !result.mineable.insert(id.to_owned()) {
                continue;
            }
            // A completed step waits for claim evidence. Earlier rewards can
            // still qualify on their own or through another unfinished branch.
            if window.is_some() && drop.confirmed_minutes >= drop.required_minutes {
                continue;
            }
            useful.extend(drop.prerequisites.iter().map(String::as_str));
        }
        result
    }

    fn check_time(
        &mut self,
        campaign: &Campaign,
        now: DateTime<Utc>,
        drops: &HashMap<&str, &Drop>,
        targets: &[&str],
    ) {
        // Use the longest prerequisite path, allowing independent branches to overlap.
        // Only reject a target if it already failed to fit at the inventory request.
        // A deadline crossed since then needs another account check first.
        struct Finish {
            checked: Option<DateTime<Utc>>,
            current: Option<DateTime<Utc>>,
            renew: bool,
        }
        let mut finishes: HashMap<&str, Finish> = HashMap::new();
        for id in &self.prerequisite_order {
            let drop = drops[id.as_str()];
            let remaining = drop.required_minutes.saturating_sub(drop.confirmed_minutes);
            if drop.claimed || remaining == 0 {
                continue;
            }
            let end = campaign.ends_at.min(drop.ends_at);
            let start = campaign.starts_at.max(drop.starts_at);
            // Unknown or disputed counters contribute no watch cost to this lower bound.
            let known = drop.confirmed_at.is_some() && !drop.progress_disputed;
            let evidence = drop
                .inventory_at
                .filter(|at| known && now - *at <= Duration::minutes(5));
            let mut checked = Some(start.max(evidence.unwrap_or(start)));
            let mut current = Some(if known { start.max(now) } else { start });
            let mut renew = evidence.is_some_and(|at| now - at >= Duration::minutes(4));
            for parent in &drop.prerequisites {
                if let Some(parent) = finishes.get(parent.as_str()) {
                    checked = checked.zip(parent.checked).map(|(a, b)| a.max(b));
                    current = current.zip(parent.current).map(|(a, b)| a.max(b));
                    renew |= parent.renew;
                }
            }
            let finish = |earliest: Option<DateTime<Utc>>, count_watch: bool| {
                let minutes = if count_watch { remaining } else { 0 };
                earliest?
                    .checked_add_signed(Duration::minutes(i64::from(minutes)))
                    .filter(|time| *time <= end)
            };
            // Prospective stars need the same budget check as existing targets.
            let checked = finish(checked, evidence.is_some());
            if checked.is_none() {
                self.insufficient_time.insert(id.clone());
            }
            finishes.insert(
                id.as_str(),
                Finish {
                    checked,
                    current: finish(current, known),
                    renew,
                },
            );
        }
        // Only refresh inventory for rewards the account is trying to earn.
        for &id in targets {
            if let Some(finish) = finishes.get(id) {
                if finish.checked.is_none() {
                    self.needs_time_refresh |= finish.renew;
                } else if finish.current.is_none() {
                    self.needs_time_refresh = true;
                }
            }
        }
    }

    pub(crate) fn reachable(&self, drop: &Drop) -> bool {
        self.paths
            .get(&drop.id)
            .is_some_and(|path| path.opens.is_some())
    }

    pub fn watch_priorities(
        &self,
        drops: &[Drop],
        target_priority: impl Fn(&Drop) -> Option<(MiningPriority, DateTime<Utc>)>,
    ) -> HashMap<String, WatchPriority> {
        let by_id: HashMap<_, _> = drops.iter().map(|d| (d.id.as_str(), d)).collect();
        let mut priorities = HashMap::new();
        for drop in drops {
            if self.mineable.contains(&drop.id)
                && drop.confirmed_minutes < drop.required_minutes
                && let Some((rank, end)) = target_priority(drop)
                && self.reachable(drop)
            {
                priorities.insert(
                    drop.id.clone(),
                    WatchPriority {
                        rank,
                        deadline: end,
                        targets: vec![drop.id.clone()],
                    },
                );
            }
        }
        // Work backwards from each reward. Shared prerequisites inherit the
        // tightest constraint, so parallel paths overlap and each cost is paid once.
        for id in self.prerequisite_order.iter().rev() {
            if let Some(priority) = priorities.get(id) {
                let end = priority.deadline;
                let rank = priority.rank;
                let targets = priority.targets.clone();
                for parent in &by_id[id.as_str()].prerequisites {
                    let drop = by_id[parent.as_str()];
                    if drop.claimed || drop.confirmed_minutes >= drop.required_minutes {
                        continue;
                    }
                    let end = end.min(drop.ends_at);
                    let rank = match rank {
                        MiningPriority::LatestStart(at, position) => {
                            MiningPriority::LatestStart(drop.latest_start(at.min(end)), position)
                        }
                        MiningPriority::Deadline(at, position) => {
                            MiningPriority::Deadline(at.min(end), position)
                        }
                        other => other,
                    };
                    priorities
                        .entry(parent.clone())
                        .and_modify(|priority| {
                            if rank < priority.rank {
                                priority.rank = rank;
                                priority.deadline = end;
                                priority.targets = targets.clone();
                            } else if rank == priority.rank {
                                priority.deadline = priority.deadline.min(end);
                                for target in &targets {
                                    if !priority.targets.contains(target) {
                                        priority.targets.push(target.clone());
                                    }
                                }
                            }
                        })
                        .or_insert_with(|| WatchPriority {
                            rank,
                            deadline: end,
                            targets: targets.clone(),
                        });
                }
            }
        }
        priorities
    }

    pub fn remaining_minutes(&self) -> u32 {
        self.mineable
            .iter()
            .filter_map(|id| self.paths.get(id).map(|path| path.remaining))
            .max()
            .unwrap_or(0)
    }
}
