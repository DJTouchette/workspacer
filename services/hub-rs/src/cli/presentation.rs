use super::serve::ServePlan;
use serde_json::{Value, json};
use std::{io::Write, net::SocketAddr};
/// Single-use operator pairing codes minted for the banner's links, one per
/// page because each works once.
pub(super) struct BannerPairing {
    pub mobile: String,
    pub remote: String,
    pub expires: String,
}

pub(super) fn banner(
    plan: &ServePlan,
    address: SocketAddr,
    mcp: Option<SocketAddr>,
    token: &str,
    worker: bool,
    tls: Option<&str>,
    pairing: Option<&BannerPairing>,
) -> Value {
    let (http, ws) = if tls.is_some() {
        ("https", "wss")
    } else {
        ("http", "ws")
    };
    let mobile_page = format!("{http}://{address}/m-next/");
    let remote_page = format!("{http}://{address}/remote");
    // The host token never goes in a URL, not even a fragment: browsers keep
    // fragments in history (and sync it) before a page can strip them. The
    // links carry a single-use, ten-minute pairing code instead, in the
    // fragment so no server, proxy or access log sees it either.
    let link = |page: &str, code: Option<&str>| match code {
        Some(code) => format!("{page}#pair={code}"),
        None => page.to_owned(),
    };
    // A hub-only control plane owns no engine, so it names none.
    let daemon = (!plan.hub_only).then(|| format!("http://127.0.0.1:{}", plan.api_port));
    let mut value = json!({"service":"workspacer-rust","hubUrl":format!("{http}://{address}"),"busUrl":format!("{ws}://{address}/bus"),"mobileUrl":link(&mobile_page, pairing.map(|p| p.mobile.as_str())),"remoteUrl":link(&remote_page, pairing.map(|p| p.remote.as_str())),"mobilePageUrl":mobile_page,"remotePageUrl":remote_page,"claudemonUrl":daemon,"mcpUrl":mcp.map(|address|format!("http://{address}/mcp")),"token":token,"database":(!plan.hub_only).then_some(&plan.database),"mode":if plan.hub_only{"hub-only"}else if worker{"worker"}else{"standalone"}});
    // Only when present: legacy consumers decode this object as strings.
    if let Some(pairing) = pairing {
        value["pairingExpires"] = pairing.expires.clone().into();
    }
    if let Some(fingerprint) = tls {
        value["tlsFingerprint"] = fingerprint.into();
    }
    value
}
pub(super) fn print_banner(banner: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(out, "Workspacer ready")?;
    for (label, key) in [
        ("Hub", "hubUrl"),
        ("Bus", "busUrl"),
        ("Remote", "remotePageUrl"),
        ("Mobile", "mobilePageUrl"),
        ("Claudemon", "claudemonUrl"),
        ("MCP", "mcpUrl"),
        ("TLS certificate SHA-256", "tlsFingerprint"),
        ("Pairing credential", "token"),
    ] {
        if let Some(value) = banner[key].as_str() {
            writeln!(out, "{label}: {value}")?;
        }
    }
    if let Some(expires) = banner["pairingExpires"].as_str() {
        writeln!(
            out,
            "Pair a browser with full control (each link works once, within 10 minutes, until {expires}):"
        )?;
        for (label, key) in [("  Remote", "remoteUrl"), ("  Mobile", "mobileUrl")] {
            if let Some(value) = banner[key].as_str() {
                writeln!(out, "{label}: {value}")?;
            }
        }
        writeln!(
            out,
            "  More links: workspacer token pair --scope triage --url <this hub's address>"
        )?;
    }
    Ok(())
}
pub(super) fn mcp_ready(value: &Value, listen: SocketAddr, hub: &str) -> bool {
    value["status"] == "ok"
        && value["service"] == "workspacer-mcp-facade"
        && value["implementation"] == "rust"
        && value["hubConnected"] == true
        && value["pluginCatalogReady"] == true
        && value["listenAddr"] == listen.to_string()
        && value["hubUrl"] == hub
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn banner_links_carry_pairing_codes_never_the_host_token_and_keep_every_endpoint() {
        let address: SocketAddr = "[::1]:7895".parse().unwrap();
        let plan = ServePlan {
            hub_only: false,
            config: "config".into(),
            home: "home".into(),
            database: "explicit.sqlite".into(),
            usage_poll_on_boot: Some(false),
            listen: address,
            api_port: 7891,
            hook_port: 7890,
            mcp: Some("127.0.0.1:7897".parse().unwrap()),
            tls: None,
        };
        let token = "spaces & plus+ slash/ question?🦀";
        let pairing = BannerPairing {
            mobile: "MOBILECODE".into(),
            remote: "REMOTECODE".into(),
            expires: "2026-12-05T10:10:00Z".into(),
        };
        let value = banner(&plan, address, plan.mcp, token, false, None, Some(&pairing));
        // Legacy consumers decode the default ready object as string values.
        let flat: std::collections::BTreeMap<String, String> =
            serde_json::from_value(value.clone()).unwrap();
        for key in [
            "busUrl",
            "remoteUrl",
            "mobileUrl",
            "remotePageUrl",
            "mobilePageUrl",
            "hubUrl",
            "claudemonUrl",
            "token",
            "pairingExpires",
        ] {
            assert!(flat.contains_key(key), "{key}");
        }
        // The host token is in no URL at all; each link carries its own
        // single-use code in the fragment, never the query.
        for (key, code) in [("remoteUrl", "REMOTECODE"), ("mobileUrl", "MOBILECODE")] {
            let url = url::Url::parse(value[key].as_str().unwrap()).unwrap();
            assert_eq!(url.query(), None, "{key}");
            assert_eq!(url.fragment(), Some(format!("pair={code}").as_str()));
        }
        assert_eq!(value["mobilePageUrl"], "http://[::1]:7895/m-next/");
        assert_eq!(value["remotePageUrl"], "http://[::1]:7895/remote");
        let encoded = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("t", token)
            .finish();
        for (key, field) in value.as_object().unwrap() {
            if key.ends_with("Url") {
                let field = field.as_str().unwrap_or_default();
                assert!(!field.contains(token), "{key}");
                assert!(!field.contains(&encoded[2..]), "{key}");
            }
        }
        assert!(value.get("tlsFingerprint").is_none());
        // No pairing store (or a hub without a token): bare pages, no field.
        let bare = banner(&plan, address, plan.mcp, token, false, None, None);
        assert_eq!(bare["mobileUrl"], "http://[::1]:7895/m-next/");
        assert!(bare.get("pairingExpires").is_none());
        let secure = banner(&plan, address, plan.mcp, token, false, Some("AB:CD"), None);
        assert_eq!(secure["hubUrl"], "https://[::1]:7895");
        assert_eq!(secure["busUrl"], "wss://[::1]:7895/bus");
        assert_eq!(secure["mobileUrl"], "https://[::1]:7895/m-next/");
        assert_eq!(secure["tlsFingerprint"], "AB:CD");
        let mut out = vec![];
        print_banner(&value, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        for key in [
            "hubUrl",
            "busUrl",
            "remoteUrl",
            "mobileUrl",
            "remotePageUrl",
            "mobilePageUrl",
            "claudemonUrl",
            "mcpUrl",
            "token",
        ] {
            assert!(out.contains(value[key].as_str().unwrap()), "{key}");
        }
        assert!(out.contains("Pairing credential"));
        assert!(out.contains("works once, within 10 minutes"));
    }
    #[test]
    fn facade_readiness_requires_exact_owned_service_listener_hub_and_catalog() {
        let address: SocketAddr = "127.0.0.1:17897".parse().unwrap();
        let hub = "ws://127.0.0.1:17895/bus";
        let valid = json!({"status":"ok","service":"workspacer-mcp-facade","implementation":"rust","hubConnected":true,"pluginCatalogReady":true,"listenAddr":address.to_string(),"hubUrl":hub});
        assert!(mcp_ready(&valid, address, hub));
        for (key, bad) in [
            ("status", json!("failed")),
            ("service", json!("other")),
            ("implementation", json!("node")),
            ("hubConnected", json!(false)),
            ("pluginCatalogReady", json!(false)),
            ("listenAddr", json!("127.0.0.1:7897")),
            ("hubUrl", json!("ws://127.0.0.1:7895/bus")),
        ] {
            let mut altered = valid.clone();
            altered[key] = bad;
            assert!(!mcp_ready(&altered, address, hub), "{key}");
            let mut missing = valid.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(!mcp_ready(&missing, address, hub), "missing {key}");
        }
    }
}
