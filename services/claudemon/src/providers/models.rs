//! The managed providers' model catalogue: [`ModelInfo`] and the shared
//! last-known-good model-list cache.

use std::collections::HashMap;
use std::sync::Arc;

/// One selectable model for a managed provider, as surfaced by the spawn
/// dialog's model picker. `id` is the value passed back as the model override
/// (the provider's own id format); `label` is the human display name; `default`
/// marks the provider's out-of-the-box choice. `effort_levels` carries the
/// model-specific reasoning-effort ids when the provider reports them (Codex's
/// `model/list` does); an empty list means the provider supplied no metadata.
/// `default_effort` is the level that applies when the session passes no effort
/// override — Codex reports it per model (`defaultReasoningEffort`), which is
/// what lets the composer's "Default" row name the level it resolves to instead
/// of leaving it a blank. Populated by each provider's `list_models`
/// (live-queried from the CLI/server at pick time).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Raw installed-catalog capacity metadata. These are capability facts,
    /// never the active session denominator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_context_window_percent: Option<u64>,
}

// ── Model-list cache ─────────────────────────────────────────────────────────
//
// Listing a managed provider's models means shelling out (a throwaway
// `codex app-server`, `opencode models`, a Pi RPC), so we don't want to do it on
// every picker-open — and those interfaces are version-fragile, so we keep the
// last-known-good list to serve if a later query fails rather than showing an
// empty picker. Keyed by "<provider>:<bin>" so different binaries don't collide.

pub(super) struct ModelCacheEntry {
    /// When it was listed; `None` for a list read back from disk, which is
    /// served as stale until this run lists again.
    pub(super) at: Option<std::time::Instant>,
    pub(super) models: Vec<ModelInfo>,
}
pub(super) static MODEL_CACHE: once_cell::sync::Lazy<
    std::sync::Mutex<std::collections::HashMap<String, ModelCacheEntry>>,
> = once_cell::sync::Lazy::new(|| {
    let saved = MODEL_CACHE_FILE
        .get()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, Vec<ModelInfo>>>(&bytes).ok())
        .unwrap_or_default();
    std::sync::Mutex::new(
        saved
            .into_iter()
            .map(|(key, models)| (key, ModelCacheEntry { at: None, models }))
            .collect(),
    )
});
/// Where listed models survive a restart, so the first picker-open after one
/// shows the last list at once instead of waiting on a provider boot.
static MODEL_CACHE_FILE: once_cell::sync::OnceCell<std::path::PathBuf> =
    once_cell::sync::OnceCell::new();

/// Persist model lists in `path`. Call once at daemon start, before any list.
pub fn persist_models_at(path: std::path::PathBuf) {
    let _ = MODEL_CACHE_FILE.set(path);
}

fn save_model_cache(cache: &HashMap<String, ModelCacheEntry>) {
    let Some(path) = MODEL_CACHE_FILE.get() else {
        return;
    };
    let lists: HashMap<&String, &Vec<ModelInfo>> = cache
        .iter()
        .map(|(key, entry)| (key, &entry.models))
        .collect();
    let Ok(bytes) = serde_json::to_vec(&lists) else {
        return;
    };
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}
pub(super) const MODEL_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
type ModelFetchResult = Result<Vec<ModelInfo>, String>;
type ModelFetch = tokio::sync::Mutex<Option<ModelFetchResult>>;
// Weak entries live only as long as an overlapping group of callers. Share
// failures as well as successes, without poisoning future retries or keeping
// arbitrary request keys alive forever. Cancellation releases the async lock:
// the next waiter takes over the query rather than waiting on a lost notifier.
static MODEL_FETCHES: once_cell::sync::Lazy<
    std::sync::Mutex<HashMap<String, std::sync::Weak<ModelFetch>>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(HashMap::new()));

fn model_fetch(key: &str) -> Arc<ModelFetch> {
    let mut fetches = MODEL_FETCHES.lock().unwrap_or_else(|e| e.into_inner());
    fetches.retain(|_, fetch| fetch.strong_count() != 0);
    if let Some(fetch) = fetches.get(key).and_then(std::sync::Weak::upgrade) {
        return fetch;
    }
    let fetch = Arc::new(tokio::sync::Mutex::new(None));
    fetches.insert(key.to_owned(), Arc::downgrade(&fetch));
    fetch
}

/// Cached models for `key`, if present and — when `max_age` is given — younger
/// than it. `None` age means "any age" (the stale last-known-good fallback).
pub(super) fn model_cache_get(
    key: &str,
    max_age: Option<std::time::Duration>,
) -> Option<Vec<ModelInfo>> {
    let cache = MODEL_CACHE.lock().ok()?;
    let entry = cache.get(key)?;
    match (max_age, entry.at) {
        (Some(_), None) => None,
        (Some(ttl), Some(at)) if at.elapsed() > ttl => None,
        _ => Some(entry.models.clone()),
    }
}

pub(super) fn model_cache_put(key: &str, models: &[ModelInfo]) {
    if let Ok(mut cache) = MODEL_CACHE.lock() {
        let changed = cache.get(key).is_none_or(|entry| entry.models != models);
        cache.insert(
            key.to_string(),
            ModelCacheEntry {
                at: Some(std::time::Instant::now()),
                models: models.to_vec(),
            },
        );
        if changed {
            save_model_cache(&cache);
        }
    }
}

/// [`cached_or_fetch`], except that a stale list is served at once while one
/// refresh runs in the background. Only a key never listed (in this run or a
/// saved one) waits on the provider.
pub(crate) async fn cached_or_refresh(
    key: String,
    fetch: impl std::future::Future<Output = anyhow::Result<Vec<ModelInfo>>> + Send + 'static,
) -> anyhow::Result<Vec<ModelInfo>> {
    let stale = model_cache_get(&key, Some(MODEL_CACHE_TTL))
        .is_none()
        .then(|| model_cache_get(&key, None))
        .flatten();
    match (stale, tokio::runtime::Handle::try_current()) {
        (Some(stale), Ok(runtime)) => {
            runtime.spawn(async move {
                if let Err(err) = cached_or_fetch(key.clone(), fetch).await {
                    tracing::debug!(?err, key, "background model list refresh failed");
                }
            });
            Ok(stale)
        }
        _ => cached_or_fetch(key, fetch).await,
    }
}

/// Wrap a provider's live model query with the shared cache: serve a fresh cache
/// hit without running `fetch`; on a miss run it and cache the result; if it
/// fails, serve the last-known-good cached list (never inventing ids) and only
/// error when we've never listed for this key. `fetch` is the query future — for
/// an `async fn` it's a no-op until awaited, so constructing it on a cache hit is
/// free.
pub(crate) async fn cached_or_fetch(
    key: String,
    fetch: impl std::future::Future<Output = anyhow::Result<Vec<ModelInfo>>>,
) -> anyhow::Result<Vec<ModelInfo>> {
    if let Some(models) = model_cache_get(&key, Some(MODEL_CACHE_TTL)) {
        return Ok(models);
    }
    let shared = model_fetch(&key);
    let mut completed = shared.lock().await;
    if let Some(result) = completed.as_ref() {
        return result.clone().map_err(anyhow::Error::msg);
    }
    // A previous group may have populated the cache between the fast-path
    // check and acquiring this key's lock.
    if let Some(models) = model_cache_get(&key, Some(MODEL_CACHE_TTL)) {
        return Ok(models);
    }
    let result = match fetch.await {
        Ok(models) => {
            model_cache_put(&key, &models);
            Ok(models)
        }
        Err(err) => match model_cache_get(&key, None) {
            Some(models) => {
                tracing::warn!(
                    ?err,
                    key,
                    "model list failed; serving last-known-good cached models"
                );
                Ok(models)
            }
            None => Err(err),
        },
    };
    *completed = Some(
        result
            .as_ref()
            .map(Clone::clone)
            .map_err(|err| format!("{err:#}")),
    );
    result
}
