//! A daemon the sampler tests stand in for the embedded engine: the same
//! `method path payload` requests, answered by an HTTP fixture server, and
//! a `close` that fails every later or in-flight read.
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

pub(crate) struct HttpDaemon {
    base: url::Url,
    http: reqwest::Client,
    closed: watch::Sender<bool>,
}
impl HttpDaemon {
    pub(crate) fn new(url: &str) -> Arc<Self> {
        let mut base = url::Url::parse(url).expect("fixture daemon URL");
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("fixture HTTP client");
        let (closed, _) = watch::channel(false);
        Arc::new(Self { base, http, closed })
    }
    pub(crate) fn close(&self) {
        self.closed.send_replace(true);
    }
    pub(crate) async fn request(
        &self,
        method: &str,
        path: &str,
        payload: Option<Value>,
    ) -> Result<Value> {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            bail!("fixture daemon is closed");
        }
        let read = async {
            let method = reqwest::Method::from_bytes(method.as_bytes())?;
            let mut request = self
                .http
                .request(method, self.base.join(path.trim_start_matches('/'))?);
            if let Some(payload) = payload {
                request = request.json(&payload);
            }
            let response = request.send().await?.error_for_status()?;
            Ok(response.json::<Value>().await?)
        };
        tokio::select! {
            biased;
            _ = closed.changed() => bail!("fixture daemon is closed"),
            result = tokio::time::timeout(Duration::from_secs(30), read) =>
                result.context("fixture daemon read deadline exceeded")?,
        }
    }
}
