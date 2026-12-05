//! Phone notifications: the devices subscribed to Web Push on the connected
//! hub (`push.list`), each with its push service, access level and delivery
//! history, and a test notification to one of them (`push.test {endpoint}`).
//! Owner reads only; pairing and tokens stay in [`super::remote`].
use crate::kernel::methods;
use crate::wire::backend::Backend;
use anyhow::{Result, ensure};
use serde_json::{Value, json};

/// One subscribed device, as `push.list` reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub endpoint: String,
    /// The push service's host, e.g. `fcm.googleapis.com`.
    pub service: String,
    /// Which phone client on which kind of device, e.g. `/m · iPhone`.
    pub client: String,
    /// The pairing's scope (`view`, `triage`, `operator`).
    pub scope: String,
    /// Subscribed with the hub's own host token rather than a pairing.
    pub host: bool,
    /// The pairing was revoked: nothing is sent to it.
    pub revoked: bool,
    pub last_success: String,
    pub last_failure: String,
    pub last_error: String,
    pub last_status: Option<u64>,
    /// Failures since the last success.
    pub failures: u64,
    pub delivered: u64,
}

impl Device {
    fn parse(value: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let endpoint = text(&value["endpoint"]);
        if endpoint.is_empty() {
            return None;
        }
        let delivery = &value["delivery"];
        Some(Self {
            service: text(&value["service"]),
            client: text(&value["client"]),
            scope: text(&value["scope"]),
            host: value["host"] == true,
            revoked: value["revoked"] == true,
            last_success: text(&delivery["lastSuccess"]),
            last_failure: text(&delivery["lastFailure"]),
            last_error: text(&delivery["lastError"]),
            last_status: delivery["lastStatus"].as_u64(),
            failures: delivery["failures"].as_u64().unwrap_or(0),
            delivered: delivery["delivered"].as_u64().unwrap_or(0),
            endpoint,
        })
    }

    /// The device's name: its client label, else its push service.
    pub fn name(&self) -> String {
        if self.client.is_empty() {
            format!("Phone ({})", service_label(&self.service))
        } else {
            self.client.clone()
        }
    }

    /// What the device may do on this hub.
    pub fn access(&self) -> &'static str {
        if self.host {
            "This machine's token"
        } else {
            super::remote::scope_label(&self.scope)
        }
    }

    /// The last delivery, in local time, or that there has been none.
    pub fn last_delivery(&self) -> String {
        match when(&self.last_success) {
            Some(at) => format!("Last delivered {at}"),
            None => "Nothing delivered yet".to_owned(),
        }
    }

    /// Why delivery is failing, when the newest attempt failed.
    pub fn problem(&self) -> Option<String> {
        if self.revoked {
            return Some("Its pairing was revoked, so nothing is sent to it.".to_owned());
        }
        let failing = self.failures > 0
            && !self.last_error.is_empty()
            && (self.last_success.is_empty() || self.last_failure >= self.last_success);
        failing.then(|| {
            let at = when(&self.last_failure)
                .map(|at| format!(" ({at})"))
                .unwrap_or_default();
            format!("Failing{at}: {}", self.last_error)
        })
    }
}

/// A push service's host as a person knows it.
pub fn service_label(host: &str) -> String {
    let known = [
        ("fcm.googleapis.com", "Google"),
        ("android.googleapis.com", "Google"),
        ("push.apple.com", "Apple"),
        ("push.services.mozilla.com", "Mozilla"),
        ("notify.windows.com", "Microsoft"),
    ];
    known
        .iter()
        .find(|(suffix, _)| host == *suffix || host.ends_with(&format!(".{suffix}")))
        .map(|(_, name)| format!("{name} push · {host}"))
        .unwrap_or_else(|| {
            if host.is_empty() {
                "unknown push service".to_owned()
            } else {
                host.to_owned()
            }
        })
}

fn when(rfc3339: &str) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(rfc3339)
        .ok()
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%b %-d, %H:%M")
                .to_string()
        })
}

/// The devices on the connected hub (a `push.list` reply, or the one a test
/// answers with).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Devices {
    pub devices: Vec<Device>,
}

impl Devices {
    pub fn parse(value: &Value) -> Self {
        Self {
            devices: value["subscriptions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Device::parse)
                .collect(),
        }
    }
}

/// How a test notification to one device went, and the devices after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tested {
    pub endpoint: String,
    pub delivered: bool,
    pub message: String,
    pub devices: Devices,
}

impl Tested {
    pub fn parse(value: &Value) -> Self {
        let result = &value["test"]["results"][0];
        let delivered = result["delivered"] == true;
        let service = service_label(result["service"].as_str().unwrap_or_default());
        let message = if result.is_null() {
            "The hub did not report how the test went.".to_owned()
        } else if delivered {
            format!("Sent through {service}. It should arrive in a moment.")
        } else {
            format!(
                "Not delivered: {}",
                result["reason"]
                    .as_str()
                    .filter(|reason| !reason.is_empty())
                    .unwrap_or("the push service refused it")
            )
        };
        Self {
            endpoint: value["endpoint"].as_str().unwrap_or_default().to_owned(),
            delivered,
            message,
            devices: Devices::parse(&value["devices"]),
        }
    }
}

pub async fn devices(backend: &Backend) -> Result<Value> {
    backend.call(methods::PUSH_LIST, json!({})).await
}

/// Send the test notification to `endpoint`, then read the devices again
/// (the test updated that device's delivery history).
pub async fn test(backend: &Backend, endpoint: &str) -> Result<Value> {
    ensure!(!endpoint.is_empty(), "Choose a device to test.");
    let test = backend
        .call(methods::PUSH_TEST, json!({"endpoint":endpoint}))
        .await?;
    let devices = backend.call(methods::PUSH_LIST, json!({})).await?;
    Ok(json!({"endpoint":endpoint,"test":test,"devices":devices}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        json!({"subscriptions":[
            {"endpoint":"https://fcm.googleapis.com/fcm/send/a","service":"fcm.googleapis.com",
             "client":"/m-next · Android","scope":"triage","revoked":false,
             "delivery":{"lastSuccess":"2026-12-05T10:00:00Z","delivered":4,"failures":0,"lastStatus":201}},
            {"endpoint":"https://web.push.apple.com/b","service":"web.push.apple.com","client":"",
             "scope":"operator","host":true,"revoked":false,
             "delivery":{"lastSuccess":"2026-12-04T10:00:00Z","lastFailure":"2026-12-05T09:00:00Z",
                 "lastError":"the push service refused this hub's VAPID credentials (403)","lastStatus":403,
                 "failures":2,"delivered":1}},
            {"endpoint":""}
        ]})
    }

    #[test]
    fn devices_read_service_access_delivery_and_failure() {
        let devices = Devices::parse(&fixture()).devices;
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name(), "/m-next · Android");
        assert_eq!(devices[0].access(), "Triage");
        assert!(devices[0].last_delivery().starts_with("Last delivered "));
        assert_eq!(devices[0].problem(), None);
        assert_eq!(devices[1].name(), "Phone (Apple push · web.push.apple.com)");
        assert_eq!(devices[1].access(), "This machine's token");
        let mut paired = devices[1].clone();
        paired.host = false;
        assert_eq!(paired.access(), "Full control");
        assert!(devices[1].problem().unwrap().contains("VAPID"));
        assert_eq!(
            service_label("updates.push.services.mozilla.com"),
            "Mozilla push · updates.push.services.mozilla.com"
        );
        assert_eq!(service_label("push.example"), "push.example");
    }

    #[test]
    fn a_test_reports_the_reason_and_the_fresh_devices() {
        let tested = Tested::parse(&json!({
            "endpoint":"https://web.push.apple.com/b",
            "test":{"devices":1,"results":[{"service":"web.push.apple.com","delivered":false,"reason":"gone quiet"}]},
            "devices":fixture()
        }));
        assert!(!tested.delivered);
        assert_eq!(tested.message, "Not delivered: gone quiet");
        assert_eq!(tested.devices.devices.len(), 2);
        let ok = Tested::parse(
            &json!({"endpoint":"e","test":{"results":[{"service":"fcm.googleapis.com","delivered":true}]}}),
        );
        assert!(ok.delivered);
        assert!(ok.message.contains("Google push"));
    }
}
