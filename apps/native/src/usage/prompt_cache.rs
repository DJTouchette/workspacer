//! When a session's prompt cache expires and what a message costs after it.
use serde_json::Value;

/// When a session's prompt cache expires and what a message costs after it
/// has. The snapshot says when, never whether: [`PromptCache::cold_at`]
/// judges against the reader's clock, so a row goes cold without a new one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PromptCache {
    pub ttl_seconds: u64,
    /// The last request that read or wrote the cache, Unix ms.
    pub last_request_at: i64,
    /// Unix ms; `last_request_at + ttl`.
    pub expires_at: i64,
    /// What the next message resends: all of it, at the write price, once cold.
    pub context_tokens: u64,
    /// The lifetime is assumed, not reported (Codex always).
    pub estimated: bool,
    /// USD for that resend with the cache expired, and with it warm. `None`
    /// when the model has no price.
    pub cold_cost_usd: Option<f64>,
    pub warm_cost_usd: Option<f64>,
}

impl PromptCache {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let field = |names: &[&str]| names.iter().find_map(|name| value.get(*name));
        let int = |names: &[&str]| field(names).and_then(Value::as_i64);
        let cost = |names: &[&str]| {
            field(names)
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v >= 0.)
        };
        Some(Self {
            ttl_seconds: field(&["ttlSeconds", "ttl_seconds"])?.as_u64()?,
            last_request_at: int(&["lastRequestAt", "last_request_at"])?,
            expires_at: int(&["expiresAt", "expires_at"])?,
            context_tokens: field(&["contextTokens", "context_tokens"])
                .and_then(Value::as_u64)
                .unwrap_or(0),
            estimated: field(&["estimated"])
                .and_then(Value::as_bool)
                .unwrap_or(false),
            cold_cost_usd: cost(&["coldCostUSD", "cold_cost_usd"]),
            warm_cost_usd: cost(&["warmCostUSD", "warm_cost_usd"]),
        })
    }

    /// Whether the cache has expired by `now` (Unix ms).
    pub fn cold_at(&self, now: i64) -> bool {
        now >= self.expires_at
    }
}

#[cfg(test)]
mod tests {
    use crate::sessions::session::Session;
    use serde_json::json;

    /// The hub's camelCase row (and the daemon's own snake_case one) carry
    /// when the cache expires; a row without the key keeps it, null clears it.
    #[test]
    fn prompt_cache_follows_the_row_and_goes_cold_on_the_clock() {
        let mut session = Session::default();
        session.merge(&json!({"sessionId":"s","promptCache":{
            "ttlSeconds":3600,"lastRequestAt":1_000,"expiresAt":3_601_000,
            "contextTokens":624_000,"estimated":false,"coldCostUSD":6.24,"warmCostUSD":0.312}}));
        let cache = session.prompt_cache.clone().unwrap();
        assert_eq!(cache.context_tokens, 624_000);
        assert_eq!(cache.cold_cost_usd, Some(6.24));
        assert!(!cache.cold_at(3_600_999));
        assert!(cache.cold_at(3_601_000));
        session.merge(&json!({"sessionId":"s","mode":"stopped"}));
        assert_eq!(session.prompt_cache.as_ref(), Some(&cache));
        session.merge(&json!({"session_id":"s","prompt_cache":{
            "ttl_seconds":600,"last_request_at":5,"expires_at":600_005,
            "context_tokens":9,"estimated":true}}));
        let codex = session.prompt_cache.clone().unwrap();
        assert!(codex.estimated);
        assert_eq!(codex.cold_cost_usd, None);
        session.merge(&json!({"sessionId":"s","promptCache":null}));
        assert_eq!(session.prompt_cache, None);
    }
}
