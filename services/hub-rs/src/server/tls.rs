//! Optional TLS for the hub's own listener (`workspacer serve --tls-cert
//! --tls-key`), with rustls and the ring provider already in the build.
//!
//! One port serves both: a connection that opens with a TLS handshake gets
//! TLS; a plain-HTTP connection is served only when it comes from this
//! machine (loopback, or the listener's own address), so local plugin
//! sidecars, the CLI and the TUI keep dialling `ws://127.0.0.1:<port>`
//! while nothing off the machine can talk to the hub in cleartext.
use super::policy;
use anyhow::{Context, Result};
use axum::Router;
use std::{net::IpAddr, path::Path, sync::Arc, time::Duration};
use tokio_rustls::rustls::{
    self,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};

/// A loaded certificate chain and key, ready to serve.
#[derive(Clone)]
pub struct Identity {
    config: Arc<rustls::ServerConfig>,
    /// SHA-256 of the leaf certificate (DER), as colon-separated hex.
    pub fingerprint: String,
}
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("tls::Identity")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

/// Load a PEM certificate chain and private key (PKCS#8, PKCS#1 or SEC1).
pub fn load(cert: &Path, key: &Path) -> Result<Identity> {
    let chain = CertificateDer::pem_file_iter(cert)
        .with_context(|| format!("cannot read TLS certificate {}", cert.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("invalid PEM in TLS certificate {}", cert.display()))?;
    anyhow::ensure!(
        !chain.is_empty(),
        "TLS certificate {} holds no certificate",
        cert.display()
    );
    let private = PrivateKeyDer::from_pem_file(key)
        .with_context(|| format!("cannot read a private key from {}", key.display()))?;
    let fingerprint = {
        use sha2::Digest;
        sha2::Sha256::digest(chain[0].as_ref())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, private)
    .context("TLS certificate and key do not match or are unsupported")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Identity {
        config: Arc::new(config),
        fingerprint,
    })
}

fn same_machine(peer: IpAddr, local: IpAddr) -> bool {
    let canonical = |ip: IpAddr| match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    let (peer, local) = (canonical(peer), canonical(local));
    peer.is_loopback() || peer == local
}

/// Serve `app` on `listener`, TLS for every connection from off the machine.
pub(crate) async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    identity: Identity,
) -> Result<()> {
    let acceptor = tokio_rustls::TlsAcceptor::from(identity.config.clone());
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            // Out of descriptors and the like: back off rather than spin.
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let local = stream.local_addr().ok().map(|addr| addr.ip());
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let mut first = [0u8; 1];
            let tls = match tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut first))
                .await
            {
                Ok(Ok(1)) => first[0] == 0x16,
                _ => return,
            };
            if tls {
                let Ok(Ok(stream)) =
                    tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await
                else {
                    return;
                };
                connection(stream, app, local, Some(peer.ip()), true).await;
            } else if local.is_some_and(|local| same_machine(peer.ip(), local)) {
                connection(stream, app, local, Some(peer.ip()), false).await;
            }
            // Plain HTTP from another machine: closed without a reply, so no
            // credential is ever read off a cleartext connection.
        });
    }
}

async fn connection<S>(
    stream: S,
    app: Router,
    local: Option<IpAddr>,
    peer: Option<IpAddr>,
    tls: bool,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tower::ServiceExt;
    let service = hyper::service::service_fn(
        move |mut request: axum::extract::Request<hyper::body::Incoming>| {
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(policy::Socket { local, peer }));
            if tls {
                request.extensions_mut().insert(super::session::Tls);
            }
            app.clone().oneshot(request.map(axum::body::Body::new))
        },
    );
    let _ = hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new())
        .serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(stream), service)
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_http_is_served_only_to_this_machine() {
        let lan: IpAddr = "192.168.1.5".parse().unwrap();
        assert!(same_machine("127.0.0.1".parse().unwrap(), lan));
        assert!(same_machine("::1".parse().unwrap(), lan));
        assert!(same_machine(lan, lan));
        assert!(same_machine("::ffff:192.168.1.5".parse().unwrap(), lan));
        assert!(!same_machine("192.168.1.6".parse().unwrap(), lan));
        assert!(!same_machine("100.64.0.9".parse().unwrap(), lan));
    }
}
