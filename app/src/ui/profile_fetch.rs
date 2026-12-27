//! When a user's profile is read again. Port of module 917445 `E` (`fetchProfile`): not while a read of it is under
//! way; not when the profile is in, with what the request asks for, and was read less than a minute ago; and a 404
//! or 429 answer is not asked again within that minute. A route stands for what a request asks for (its type, mutual
//! servers and friends, server).

use super::Root;
use crate::net::Request;
use dc_state::Id;
use std::collections::{HashMap, HashSet};

/// 917445: a profile read is stale a minute after it ended (`6e4`).
const STALE_MS: u64 = 60_000;
/// Minimum spacing between automatic lazy banner profile fetches for call participants.
const CALL_BANNER_GAP_MS: u64 = 450;

pub(super) fn call_banner_route(user: Id, guild: Option<Id>) -> String {
    let mut route = format!(
        "/users/{user}/profile?type=popout&with_mutual_guilds=false&with_mutual_friends=false&with_mutual_friends_count=false"
    );
    if let Some(guild) = guild {
        route.push_str(&format!("&guild_id={guild}"));
    }
    route
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Read {
    user: Id,
    in_flight: bool,
    /// `fetchEndedAt`; 0 before the first answer.
    ended_ms: u64,
    /// The failed answer's status (`fetchError.status`), 0 when it succeeded.
    status: u16,
}

/// The profile reads by route.
#[derive(Debug, Default)]
pub(super) struct ProfileFetches {
    reads: HashMap<String, Read>,
    call_banner_attempted: HashSet<(Id, Option<Id>)>,
    call_banner_last_ms: u64,
    call_banner_backoff_until_ms: u64,
    call_banner_timer_armed: bool,
}

impl ProfileFetches {
    /// Whether `route` (a read of `user`) goes out now, `have` saying the profile is already in. Marks it started.
    fn start(&mut self, user: Id, route: &str, have: bool, now_ms: u64) -> bool {
        let read = self.reads.get(route).copied();
        if read.is_some_and(|read| read.in_flight) {
            return false;
        }
        let ended = read.map_or(0, |read| read.ended_ms);
        let stale = now_ms.saturating_sub(ended) >= STALE_MS;
        if read.is_some_and(|read| matches!(read.status, 404 | 429)) && !stale {
            return false;
        }
        // In with what this route asks for (it was answered) and fresh: nothing to read.
        if have && read.is_some_and(|read| read.ended_ms > 0) && !stale {
            return false;
        }
        self.reads.insert(
            route.to_owned(),
            Read {
                user,
                in_flight: true,
                ended_ms: ended,
                status: read.map_or(0, |read| read.status),
            },
        );
        true
    }

    /// The servers the reads of `user` under way ask about (`guild_id`), each once.
    fn guilds_asked(&self, user: Id) -> Vec<Id> {
        let mut guilds: Vec<Id> = self
            .reads
            .iter()
            .filter(|(_, read)| read.user == user && read.in_flight)
            .filter_map(|(route, _)| {
                route
                    .split(['?', '&'])
                    .find_map(|part| part.strip_prefix("guild_id=")?.parse().ok())
            })
            .collect();
        guilds.sort_unstable();
        guilds.dedup();
        guilds
    }

    /// `USER_PROFILE_FETCH_SUCCESS` / `_FAILURE`: the reads of `user` under way have ended, with `status` (0 for a
    /// success).
    fn ended(&mut self, user: Id, status: u16, now_ms: u64) {
        if status == 429 {
            self.call_banner_backoff_until_ms = self
                .call_banner_backoff_until_ms
                .max(now_ms.saturating_add(STALE_MS));
        }
        for read in self.reads.values_mut() {
            if read.user == user && read.in_flight {
                read.in_flight = false;
                read.ended_ms = now_ms;
                read.status = status;
            }
        }
    }

    pub(super) fn needs_call_banner_fetch(
        &self,
        user: Id,
        guild: Option<Id>,
        has_local_banner: bool,
        cached_profile: Option<&serde_json::Value>,
    ) -> bool {
        if user == 0 || has_local_banner || self.call_banner_attempted.contains(&(user, guild)) {
            return false;
        }
        if let Some(body) = cached_profile
            && body["fetch_failed"] != true
        {
            match guild {
                None => return false,
                Some(g) => {
                    let cached_guild = body["guild_member_profile"]["guild_id"]
                        .as_str()
                        .and_then(|s| s.parse::<Id>().ok());
                    if cached_guild == Some(g) {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub(super) fn take_due_call_banner(
        &mut self,
        queue: &[(Id, Option<Id>)],
        now_ms: u64,
        has_local: impl Fn(Id) -> bool,
        needs_fetch: impl Fn(Id, Option<Id>) -> bool,
    ) -> (Option<(Id, Option<Id>, String)>, Option<u64>) {
        let mut pending: Vec<(Id, Option<Id>)> = Vec::new();
        for &(user, guild) in queue {
            if user == 0
                || has_local(user)
                || self.call_banner_attempted.contains(&(user, guild))
                || !needs_fetch(user, guild)
                || pending.contains(&(user, guild))
            {
                continue;
            }
            pending.push((user, guild));
        }
        let Some(&(user, guild)) = pending.first() else {
            return (None, None);
        };
        if now_ms < self.call_banner_backoff_until_ms {
            return (None, Some(self.call_banner_backoff_until_ms - now_ms));
        }
        let elapsed = now_ms.saturating_sub(self.call_banner_last_ms);
        if self.call_banner_last_ms > 0 && elapsed < CALL_BANNER_GAP_MS {
            return (None, Some(CALL_BANNER_GAP_MS - elapsed));
        }
        self.call_banner_attempted.insert((user, guild));
        self.call_banner_last_ms = now_ms;
        let next_wait = (pending.len() > 1).then_some(CALL_BANNER_GAP_MS);
        (
            Some((user, guild, call_banner_route(user, guild))),
            next_wait,
        )
    }
}

/// The server `body["guild_member"]` is a member of. Only a member with a profile of their own there names it
/// (`guild_member_profile.guild_id`); else it is the server the read under way asks about, unless reads of two are.
fn member_guild(asked: &[Id], body: &serde_json::Value) -> Option<Id> {
    if !body["guild_member"].is_object() {
        return None;
    }
    match body["guild_member_profile"]["guild_id"].as_str() {
        Some(named) => named.parse().ok().filter(|named| asked.contains(named)),
        None => match asked {
            [guild] => Some(*guild),
            _ => None,
        },
    }
}

impl Root {
    /// Queues a lazy, deduplicated profile fetch for a call participant whose banner metadata is not cached yet.
    pub(super) fn want_call_banner_profile(&self, user: Id, guild: Option<Id>) {
        let has_local_banner = self.local_media(user, "banner").is_some();
        let cached = self.fetched.get(&format!("profile:{user}"));
        if !self
            .profile_fetches
            .needs_call_banner_fetch(user, guild, has_local_banner, cached)
        {
            return;
        }
        let mut wants = self.call_profile_wants.borrow_mut();
        if !wants.contains(&(user, guild)) {
            wants.push((user, guild));
        }
    }

    /// Dispatches at most one queued call-banner profile fetch per tick with gentle rate limiting.
    pub(super) fn flush_call_banner_profiles(&mut self, cx: &mut gpui::Context<Self>) {
        let queue = std::mem::take(&mut *self.call_profile_wants.borrow_mut());
        if queue.is_empty() {
            return;
        }
        let now = now_ms();
        let (due, next_wait) = {
            let local = &self.local;
            let images = &self.images;
            let fetched = &self.fetched;
            let owner = local.owner;
            let sharing = crate::plugins::local_cosmetics::sharing_enabled();
            let plugin_on = crate::plugin_on!("LocalCosmetics");
            let has_local = |uid: Id| {
                if !plugin_on {
                    return false;
                }
                let allowed = owner == Some(uid)
                    || (sharing && local.shared.entries.get(&uid).is_some_and(|e| !e.muted));
                allowed
                    && local
                        .media
                        .get(&(uid, "banner"))
                        .is_some_and(|k| images.get(k).is_some())
            };
            let needs_fetch = |uid: Id, guild: Option<Id>| {
                let body = fetched.get(&format!("profile:{uid}"));
                if let Some(body) = body
                    && body["fetch_failed"] != true
                {
                    match guild {
                        None => return false,
                        Some(g) => {
                            let cached_guild = body["guild_member_profile"]["guild_id"]
                                .as_str()
                                .and_then(|s| s.parse::<Id>().ok());
                            if cached_guild == Some(g) {
                                return false;
                            }
                        }
                    }
                }
                true
            };
            self.profile_fetches
                .take_due_call_banner(&queue, now, has_local, needs_fetch)
        };
        if let Some((user, _guild, route)) = due {
            self.fetch_user_profile(user, route);
        }
        if let Some(wait_ms) = next_wait
            && !self.profile_fetches.call_banner_timer_armed
        {
            self.profile_fetches.call_banner_timer_armed = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(wait_ms.max(50)))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.profile_fetches.call_banner_timer_armed = false;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// Reads `user`'s profile with `route` into `profile:<user>`, as `fetchProfile` decides.
    pub(super) fn fetch_user_profile(&mut self, user: Id, route: String) {
        let key = format!("profile:{user}");
        let have = self
            .fetched
            .get(&key)
            .is_some_and(|body| body["fetch_failed"] != true);
        if self.profile_fetches.start(user, &route, have, now_ms()) {
            let _ = self.requests.send(Request::Fetch { key, route });
        }
    }

    /// A `profile:<user>` answer came in. Module 803306 `eO` stores its `guild_member` for every read that names a
    /// server (`GUILD_MEMBER_PROFILE_UPDATE`, 696451): the popout of a member nothing else has sent gets their
    /// nickname, roles and colour from it, and so does every other place that shows them.
    pub(super) fn profile_answered(&mut self, key: &str, body: &serde_json::Value) {
        let Some(user) = key
            .strip_prefix("profile:")
            .and_then(|user| user.parse::<Id>().ok())
        else {
            return;
        };
        let status = if body["fetch_failed"] == true {
            body["status"].as_u64().unwrap_or(0) as u16
        } else {
            0
        };
        let asked = self.profile_fetches.guilds_asked(user);
        self.profile_fetches.ended(user, status, now_ms());
        if let Some(guild) = member_guild(&asked, body)
            && self.stores.guild(guild).is_some()
        {
            self.stores
                .members
                .apply_member(guild, &body["guild_member"], Some(&body["user"]));
        }
        super::memory_trim::touch_profile_key(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str = "/users/7/profile?type=sidebar";

    #[test]
    fn a_profile_is_read_once_a_minute_and_never_twice_at_once() {
        let mut reads = ProfileFetches::default();
        assert!(reads.start(7, ROUTE, false, 1_000));
        // Opening the DM again before the answer: no second read.
        assert!(!reads.start(7, ROUTE, false, 1_500));
        reads.ended(7, 0, 2_000);
        // Back and forth between channels within the minute: the profile is in.
        assert!(!reads.start(7, ROUTE, true, 5_000));
        assert!(!reads.start(7, ROUTE, true, 61_999));
        assert!(reads.start(7, ROUTE, true, 62_000));
    }

    #[test]
    fn a_member_belongs_to_the_server_the_read_asked_about() {
        let mut reads = ProfileFetches::default();
        let route = |guild: Id| format!("/users/7/profile?type=popout&guild_id={guild}");
        let plain =
            serde_json::json!({"guild_member": {"roles": []}, "guild_member_profile": null});
        let named = serde_json::json!({
            "guild_member": {"roles": []}, "guild_member_profile": {"guild_id": "9"}
        });
        assert!(reads.start(7, ROUTE, false, 1_000));
        assert_eq!(member_guild(&reads.guilds_asked(7), &plain), None);
        assert!(reads.start(7, &route(8), false, 1_000));
        assert!(reads.start(3, &route(4), false, 1_000));
        assert_eq!(member_guild(&reads.guilds_asked(7), &plain), Some(8));
        // Two servers asked about at once: only an answer that names its server is taken.
        assert!(reads.start(7, &route(9), false, 1_000));
        assert_eq!(member_guild(&reads.guilds_asked(7), &plain), None);
        assert_eq!(member_guild(&reads.guilds_asked(7), &named), Some(9));
        reads.ended(7, 0, 2_000);
        assert!(reads.guilds_asked(7).is_empty());
    }

    #[test]
    fn another_route_asks_for_other_parts() {
        let mut reads = ProfileFetches::default();
        assert!(reads.start(7, ROUTE, false, 1_000));
        reads.ended(7, 0, 2_000);
        assert!(reads.start(7, "/users/7/profile?type=popout", true, 3_000));
    }

    #[test]
    fn a_missing_or_limited_profile_waits_a_minute_and_other_failures_retry() {
        let mut reads = ProfileFetches::default();
        assert!(reads.start(7, ROUTE, false, 1_000));
        reads.ended(7, 429, 2_000);
        assert!(!reads.start(7, ROUTE, false, 30_000));
        assert!(reads.start(7, ROUTE, false, 62_000));
        reads.ended(7, 500, 63_000);
        assert!(reads.start(7, ROUTE, false, 64_000));
    }

    #[test]
    fn call_banner_hydration_deduplicates_skips_cached_and_rate_limits() {
        let mut reads = ProfileFetches::default();
        let no_banner = serde_json::json!({"user_profile": {"banner": null}});
        assert!(!reads.needs_call_banner_fetch(7, None, true, None));
        assert!(!reads.needs_call_banner_fetch(7, None, false, Some(&no_banner)));
        assert!(reads.needs_call_banner_fetch(7, Some(99), false, Some(&no_banner)));

        let guild_cached = serde_json::json!({
            "user_profile": {"banner": null},
            "guild_member_profile": {"guild_id": "99", "banner": null}
        });
        assert!(!reads.needs_call_banner_fetch(7, Some(99), false, Some(&guild_cached)));

        let queue = [(1, None), (1, None), (2, Some(99))];
        let (first, wait) = reads.take_due_call_banner(&queue, 1_000, |_| false, |_, _| true);
        assert_eq!(first.map(|(u, _, _)| u), Some(1));
        assert_eq!(wait, Some(CALL_BANNER_GAP_MS));

        // Too soon for user 2.
        let (second, wait) = reads.take_due_call_banner(&queue, 1_100, |_| false, |_, _| true);
        assert!(second.is_none());
        assert_eq!(wait, Some(CALL_BANNER_GAP_MS - 100));

        // After gap, user 2 dispatches and queue is now exhausted.
        let (third, wait) = reads.take_due_call_banner(&queue, 1_500, |_| false, |_, _| true);
        assert_eq!(third.map(|(u, g, _)| (u, g)), Some((2, Some(99))));
        assert_eq!(wait, None);

        // User 1 and 2 are never re-requested even if passed again.
        let (fourth, wait) = reads.take_due_call_banner(&queue, 99_000, |_| false, |_, _| true);
        assert!(fourth.is_none());
        assert_eq!(wait, None);

        // 429 triggers backoff.
        reads.ended(2, 429, 2_000);
        let (blocked, wait) =
            reads.take_due_call_banner(&[(3, None)], 5_000, |_| false, |_, _| true);
        assert!(blocked.is_none());
        assert_eq!(wait, Some(STALE_MS - 3_000));
    }
}
