//! Remote access over Tailscale: the hub is served at `https://<node>.ts.net`
//! by Tailscale Serve, and phones pair with single-use, ten-minute pairing
//! codes that become revocable, expiring device sessions. Every change runs on
//! the connected hub as its owner; nothing here shells out.
use crate::kernel::methods;
use crate::wire::backend::Backend;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// `tailscale serve` the hub over HTTPS, or reset Serve.
    Serve(bool),
    /// Mint a single-use pairing code for one scope. Triage alone can be let
    /// message agents that run without asking for permission.
    Pair {
        scope: String,
        drives_full_access: bool,
    },
    /// Revoke a pairing or device session by its non-secret id.
    Revoke(String),
    /// Let one paired device decide proposed ticket changes, or stop it.
    TicketApprovals { id: String, enabled: bool },
    /// Let one paired device answer which sites agents' browsers may open, or
    /// stop it.
    SiteApprovals { id: String, enabled: bool },
}

/// Pairing scopes, least to most access, with the label and the consequence
/// shown beside the QR code.
pub const SCOPES: [(&str, &str, &str); 3] = [
    (
        "view",
        "Read-only",
        "Can watch sessions and transcripts, but cannot control them.",
    ),
    (
        "triage",
        "Triage",
        "Can approve or deny tool use, message agents that ask for permission, and interrupt. Those agents do what the message says, files and commands included, asking first as you set them to. Cannot answer an agent's questions, start sessions, open terminals or change Git itself.",
    ),
    (
        "operator",
        "Full control",
        "Full session control, including starting sessions and terminals. Whoever pairs with it controls this machine.",
    ),
];

pub const TAILSCALE_DOWNLOAD: &str = "https://tailscale.com/download";

/// The scope a share starts on: the lowest that can approve and reply from
/// a phone. Full control has to be chosen.
pub const DEFAULT_SCOPE: &str = "triage";

/// The hub labels long-lived pairing links `Remote Control: <scope>` and the
/// device sessions phones hold `Remote Control: <scope> device`; it only
/// lists and revokes records labelled like this.
fn pairing_label(scope: &str) -> String {
    format!("Remote Control: {scope}")
}
fn device_label(scope: &str) -> String {
    format!("Remote Control: {scope} device")
}

/// A paired device, or a long-lived link from before pairing codes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pairing {
    /// Non-secret: what revoking names.
    pub id: String,
    pub scope: String,
    pub created: String,
    /// When a device session ends unless used (sliding); empty for an old link.
    pub expires: String,
    /// A device session (true), or an old long-lived link (false).
    pub device: bool,
    /// What the hub calls it, e.g. "iPhone (paired 3 Dec 2026)".
    pub name: String,
    /// It may decide proposed ticket changes now.
    pub approves_tickets: bool,
    /// The owner may give it that right.
    pub may_approve_tickets: bool,
    /// It may answer which sites agents' browsers may open now.
    pub decides_sites: bool,
    /// The owner may give it that right.
    pub may_decide_sites: bool,
    /// A Triage pairing that may message agents that run without asking.
    pub drives_full_access: bool,
}

/// A pairing code just minted for the link on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PairingCode {
    pub code: String,
    pub scope: String,
    pub expires: String,
    /// Whoever redeems it may message agents that run without asking.
    pub drives_full_access: bool,
}

impl PairingCode {
    fn parse(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().unwrap_or_default().to_owned();
        let code = Self {
            code: text("code"),
            scope: text("scope"),
            expires: text("expires"),
            drives_full_access: value["drivesFullAccess"] == true,
        };
        (!code.code.is_empty() && !code.scope.is_empty()).then_some(code)
    }
    /// Whole minutes left to redeem it, or `None` once it has expired.
    pub fn minutes_left(&self, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
        let at = chrono::DateTime::parse_from_rfc3339(&self.expires).ok()?;
        let left = at.with_timezone(&chrono::Utc) - now;
        (left > chrono::Duration::zero()).then_some((left.num_seconds() + 59) / 60)
    }
}

/// What the Remote settings show, read from [`state`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Remote {
    /// Tailscale is installed, running and signed in on the hub's machine.
    pub available: bool,
    /// This node's MagicDNS name, e.g. `host.tailnet.ts.net`.
    pub magic_name: String,
    /// Tailscale Serve currently forwards HTTPS to the hub.
    pub serving: bool,
    pub can_serve: bool,
    /// The one-time fix when Serve cannot be changed yet.
    pub hint: String,
    /// The hub refused or could not read Tailscale status.
    pub error: String,
    pub can_manage_tokens: bool,
    pub pairings: Vec<Pairing>,
    /// The code minted by the change this state answers, if it was a pairing.
    pub code: Option<PairingCode>,
}

impl Remote {
    pub fn parse(value: &Value) -> Self {
        let tailscale = &value["tailscale"];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let pairings = value["tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|record| {
                let scope = record["scope"].as_str().unwrap_or_default();
                let label = record["label"].as_str().unwrap_or_default();
                let device = label == device_label(scope);
                (device || label == pairing_label(scope)).then(|| Pairing {
                    id: text(&record["id"]),
                    scope: text(&record["scope"]),
                    created: text(&record["created"]),
                    expires: text(&record["expires"]),
                    device,
                    name: text(&record["deviceName"]),
                    approves_tickets: record["approvesTickets"] == true,
                    may_approve_tickets: record["mayApproveTickets"] == true,
                    decides_sites: record["decidesSites"] == true,
                    may_decide_sites: record["mayDecideSites"] == true,
                    drives_full_access: record["drivesFullAccess"] == true,
                })
            })
            .filter(|pairing| !pairing.id.is_empty())
            .collect();
        Self {
            available: tailscale["available"] == true,
            magic_name: text(&tailscale["magicName"]),
            serving: tailscale["serveActive"] == true,
            can_serve: tailscale["canServe"] == true,
            hint: text(&tailscale["hint"]),
            error: text(&value["tailscaleError"]),
            can_manage_tokens: value["pairing"]["canManageTokens"] == true,
            pairings,
            code: PairingCode::parse(&value["code"]),
        }
    }
    /// HTTPS is live, so a phone can open the hub by name.
    pub fn reachable(&self) -> bool {
        self.available && self.serving && !self.magic_name.is_empty()
    }
    /// The phone link for `code`, once HTTPS is live.
    pub fn phone_url(&self, code: &PairingCode) -> Option<String> {
        self.reachable()
            .then(|| phone_url(&self.magic_name, &code.code))
            .filter(|url| !url.is_empty())
    }
    /// How other devices reach this hub, and whether that path is encrypted.
    pub fn encryption(&self) -> &'static str {
        if self.reachable() {
            "Encrypted: phones reach this hub over HTTPS through Tailscale Serve; the hub itself listens only on this computer."
        } else {
            "Not shared: the hub listens only on this computer."
        }
    }
}

/// `https://<node>/m-next/#pair=…`, or empty when the name is not a valid host.
/// The code rides in the fragment, which a browser never sends to a server,
/// proxy or log; the page redeems it once and wipes it from the address bar.
pub fn phone_url(magic_name: &str, code: &str) -> String {
    let mut url = url::Url::parse("https://localhost/m-next/").expect("static URL");
    if url.set_host(Some(magic_name)).is_err() {
        return String::new();
    }
    let fragment = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("pair", code)
        .finish();
    url.set_fragment(Some(&fragment));
    url.into()
}

/// A Tailscale admin link inside a hint, so it can be a button.
pub fn hint_link(hint: &str) -> Option<&str> {
    hint.split_whitespace()
        .find(|word| word.starts_with("https://"))
        .map(|word| word.trim_end_matches(['.', ',', ')']))
}

pub fn scope_label(scope: &str) -> &'static str {
    SCOPES
        .iter()
        .find(|(id, ..)| *id == scope)
        .map(|(_, label, _)| *label)
        .unwrap_or("Unknown access")
}

pub async fn state(backend: &Backend) -> Result<Value> {
    let (tailscale, pairing) = tokio::join!(
        backend.call(methods::REMOTE_TAILSCALE_INFO, json!({})),
        backend.call(methods::REMOTE_PAIRING_INFO, json!({}))
    );
    let pairing = pairing?;
    let tokens = if pairing["canManageTokens"] == true {
        backend.call(methods::REMOTE_TOKENS_LIST, json!({})).await?
    } else {
        json!([])
    };
    Ok(match tailscale {
        Ok(tailscale) => json!({"tailscale":tailscale,"pairing":pairing,"tokens":tokens}),
        Err(error) => json!({
            "tailscale":null,"tailscaleError":error.to_string(),
            "pairing":pairing,"tokens":tokens
        }),
    })
}

/// Apply one owner change, then answer with the refreshed [`state`].
pub async fn apply(backend: &Backend, action: &Action) -> Result<Value> {
    match action {
        Action::Serve(enabled) => {
            backend
                .call(methods::REMOTE_TAILSCALE_SERVE, json!({"enabled":enabled}))
                .await?
        }
        Action::Pair {
            scope,
            drives_full_access,
        } => {
            ensure!(
                SCOPES.iter().any(|(id, ..)| id == scope),
                "Unknown pairing scope"
            );
            // Named only when chosen, so an older hub is asked what it knows.
            let mut params = json!({"scope":scope});
            if *drives_full_access {
                params["drivesFullAccess"] = json!(true);
            }
            let code = backend.call(methods::REMOTE_PAIRING_CODE, params).await?;
            let mut state = state(backend).await?;
            state["code"] = code;
            return Ok(state);
        }
        Action::Revoke(id) => {
            backend
                .call(methods::REMOTE_TOKEN_REVOKE, json!({"id":id}))
                .await?
        }
        Action::TicketApprovals { id, enabled } => {
            backend
                .call(
                    methods::REMOTE_SET_TICKET_APPROVALS,
                    json!({"id":id,"enabled":enabled}),
                )
                .await?
        }
        Action::SiteApprovals { id, enabled } => {
            backend
                .call(
                    methods::REMOTE_SET_SITE_APPROVALS,
                    json!({"id":id,"enabled":enabled}),
                )
                .await?
        }
    };
    state(backend).await
}

/// A QR code for `text` as rows of dark modules, without a quiet zone.
pub fn qr_modules(text: &str) -> Option<Vec<Vec<bool>>> {
    let code = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let size = code.size();
    Some(
        (0..size)
            .map(|y| (0..size).map(|x| code.get_module(x, y)).collect())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(serving: bool) -> Value {
        json!({
            "tailscale":{"available":true,"magicName":"node.tailnet.ts.net","serveActive":serving,"canServe":true},
            "pairing":{"scope":"operator","canManageTokens":true},
            "tokens":[
                {"id":"id-view","token":"t-view","scope":"view","label":"Remote Control: view","created":"2026-10-02T10:00:00Z"},
                {"id":"id-phone","token":"","scope":"triage","label":"Remote Control: triage device","created":"2026-11-02T10:00:00Z","expires":"2026-12-02T10:00:00Z"},
                {"id":"id-mislabelled","token":"t-mislabelled","scope":"triage","label":"Remote Control: operator"},
                {"id":"id-node","token":"t-node","scope":"provider","label":"Node: fly"}
            ],
            "code":{"code":"ABCDEFGHIJKLMNOPQRSTUVWX","scope":"triage","expires":"2026-12-05T10:10:00Z"}
        })
    }

    #[test]
    fn only_hub_labelled_pairings_and_devices_are_listed() {
        let remote = Remote::parse(&fixture(true));
        assert_eq!(remote.pairings.len(), 2);
        let link = &remote.pairings[0];
        assert_eq!((link.id.as_str(), link.device), ("id-view", false));
        let phone = &remote.pairings[1];
        assert_eq!((phone.id.as_str(), phone.device), ("id-phone", true));
        assert_eq!(phone.expires, "2026-12-02T10:00:00Z");
        assert!(remote.can_manage_tokens);
        assert_eq!(remote.code.as_ref().unwrap().scope, "triage");
        assert_eq!(DEFAULT_SCOPE, "triage");
    }

    #[test]
    fn a_device_says_its_name_and_what_it_may_decide() {
        let row = json!({"id":"p","scope":"operator","label":"Remote Control: operator device",
            "deviceName":"iPhone (paired 3 Dec 2026)","mayApproveTickets":true,"approvesTickets":true,
            "mayDecideSites":true,"decidesSites":false});
        let phone = Remote::parse(&json!({"tokens":[row]})).pairings.remove(0);
        assert_eq!(phone.name, "iPhone (paired 3 Dec 2026)");
        assert!(phone.may_approve_tickets && phone.approves_tickets);
        assert!(phone.may_decide_sites && !phone.decides_sites);
        // An older hub says neither: no switch, and nothing claimed.
        let old = Remote::parse(&fixture(true)).pairings.remove(1);
        assert!(old.name.is_empty() && !old.may_approve_tickets && !old.approves_tickets);
        assert!(!old.may_decide_sites && !old.decides_sites);
    }

    #[test]
    fn phone_links_need_live_https_and_carry_the_code_in_the_fragment() {
        let serving = Remote::parse(&fixture(true));
        let code = serving.code.clone().unwrap();
        assert_eq!(
            serving.phone_url(&code).as_deref(),
            Some("https://node.tailnet.ts.net/m-next/#pair=ABCDEFGHIJKLMNOPQRSTUVWX")
        );
        let url = url::Url::parse(&serving.phone_url(&code).unwrap()).unwrap();
        assert_eq!(url.query(), None, "never in the query a server would log");
        assert_eq!(Remote::parse(&fixture(false)).phone_url(&code), None);
        assert_eq!(
            phone_url("node.ts.net", "a+b/c"),
            "https://node.ts.net/m-next/#pair=a%2Bb%2Fc"
        );
        assert_eq!(phone_url("bad host/", "x"), "");
    }

    #[test]
    fn codes_count_down_and_expire() {
        let code = PairingCode {
            code: "c".into(),
            scope: "triage".into(),
            expires: "2026-12-05T10:10:00Z".into(),
            drives_full_access: false,
        };
        let at = |raw: &str| {
            chrono::DateTime::parse_from_rfc3339(raw)
                .unwrap()
                .with_timezone(&chrono::Utc)
        };
        assert_eq!(code.minutes_left(at("2026-12-05T10:00:00Z")), Some(10));
        assert_eq!(code.minutes_left(at("2026-12-05T10:09:30Z")), Some(1));
        assert_eq!(code.minutes_left(at("2026-12-05T10:10:00Z")), None);
        assert!(PairingCode::parse(&json!({"code":"","scope":"view"})).is_none());
    }

    #[test]
    fn the_share_path_says_whether_it_is_encrypted() {
        assert!(
            Remote::parse(&fixture(true))
                .encryption()
                .starts_with("Encrypted: ")
        );
        assert!(
            Remote::parse(&fixture(false))
                .encryption()
                .starts_with("Not shared: ")
        );
    }

    #[test]
    fn triage_does_not_claim_to_answer_questions() {
        let triage = SCOPES.iter().find(|(id, ..)| *id == "triage").unwrap().2;
        assert!(
            triage.contains("Cannot answer"),
            "sessions.answer is operator-only"
        );
        assert!(
            triage.contains("files and commands"),
            "a message has the agent change files and run commands"
        );
    }

    #[test]
    fn refused_status_is_reported_not_treated_as_missing_tailscale() {
        let remote = Remote::parse(&json!({
            "tailscale":null,"tailscaleError":"remote.tailscaleInfo requires the server owner",
            "pairing":{"canManageTokens":false},"tokens":[]
        }));
        assert!(!remote.available);
        assert!(remote.error.contains("server owner"));
    }

    #[test]
    fn hint_links_drop_trailing_punctuation() {
        assert_eq!(
            hint_link(
                "Enable Tailscale Serve for your tailnet once: https://login.tailscale.com/f/serve?node=n1."
            ),
            Some("https://login.tailscale.com/f/serve?node=n1")
        );
        assert_eq!(hint_link("Run sudo tailscale set --operator=$USER"), None);
    }

    #[test]
    fn qr_codes_are_square() {
        let modules =
            qr_modules("https://node.tailnet.ts.net/m-next/#pair=ABCDEFGHIJKLMNOPQRSTUVWX")
                .unwrap();
        assert!(modules.len() >= 21);
        assert!(modules.iter().all(|row| row.len() == modules.len()));
        assert!(modules.iter().flatten().any(|dark| *dark));
    }
}
