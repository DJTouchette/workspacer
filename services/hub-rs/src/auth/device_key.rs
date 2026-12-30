//! A paired device that proves who it is with a key instead of a cookie: how
//! a phone page served by one hub uses another (`server::device`). The device
//! keeps the private half where no script can read it; the store holds the
//! public half and the one page origin it was paired from.
//!
//! The record is an ordinary device session (scope, sliding expiry, listed
//! and revoked like any other) whose bearer secret nobody was ever told, so
//! only the key opens it.
use super::{Record, credential_eq, live, load, new_session, refresh_record, store_session};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::path::Path;

/// The token-store key of `{"key": <public key>, "page": <origin>}`.
const DEVICE_KEY: &str = "deviceKey";

/// The public half of a device's key and the page origin that may use it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeviceKey {
    /// An uncompressed P-256 point (65 bytes), as WebCrypto exports `raw`.
    pub public: Vec<u8>,
    pub page: String,
}

impl DeviceKey {
    /// The key in a pairing request, or refused: checked before the code is
    /// spent on it.
    pub(crate) fn parse(key: &str, page: &str) -> Result<Self> {
        let public = URL_SAFE_NO_PAD.decode(key)?;
        ensure!(
            public.len() == 65 && public[0] == 4,
            "the device key is not an uncompressed P-256 point"
        );
        ensure!(!page.is_empty(), "the device key names no page");
        Ok(Self {
            public,
            page: page.to_owned(),
        })
    }
}

impl Record {
    pub(crate) fn device_key(&self) -> Option<DeviceKey> {
        if !self.is_session() || !self.token.is_empty() {
            return None;
        }
        let held = self.metadata.get(DEVICE_KEY)?;
        DeviceKey::parse(held["key"].as_str()?, held["page"].as_str()?).ok()
    }
}

/// The device session a redeemed pairing code buys for `key`.
pub(crate) fn mint_keyed(
    path: &Path,
    grant: crate::pairing::Grant,
    key: &DeviceKey,
) -> Result<Record> {
    // The secret is dropped here: the record answers to its key alone.
    let (secret, mut record) = new_session(grant.scope, "")?;
    if grant.drives_full_access {
        record.allow_full_access()?;
    }
    record.metadata.insert(
        DEVICE_KEY.into(),
        serde_json::json!({"key": URL_SAFE_NO_PAD.encode(&key.public), "page": key.page}),
    );
    store_session(path, (secret, record)).map(|(_, record)| record)
}

/// The live device `id` names, if it is one with a key.
pub(crate) fn find_keyed<'a>(records: &'a [Record], id: &str) -> Option<&'a Record> {
    if id.is_empty() {
        return None;
    }
    records
        .iter()
        .find(|r| r.device_key().is_some() && credential_eq(&r.token_hash, id))
        .filter(|r| live(records, r))
}

/// [`super::refresh_session`] for a device with a key.
pub(crate) fn refresh_keyed(path: &Path, id: &str) -> Result<Option<Record>> {
    refresh_record(path, find_keyed(&load(path)?, id).cloned())
}
