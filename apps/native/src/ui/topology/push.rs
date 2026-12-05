//! Settings → Remote → Phone notifications: every device subscribed to Web
//! Push on the connected hub, with its push service, access level, last
//! delivery and why it is failing, and a test notification per device. The
//! list and a test use separate request keys, so a refresh never cancels a
//! test that is out.
use super::*;
use wks_native::requests::TopologyRequest;
use wks_native::topology::push::{Device, service_label};

impl Workspace {
    /// Read the devices again (when Remote opens, or on Refresh).
    pub(in crate::ui) fn refresh_push_devices(&mut self, cx: &mut Context<Self>) {
        if !self.view.topology.push_test.is_loading() {
            self.request(TopologyRequest::PushDevices, cx);
        }
    }

    fn push_busy(&self) -> bool {
        self.view.topology.push_devices.is_loading() || self.view.topology.push_test.is_loading()
    }

    fn send_push_test(&mut self, endpoint: String, cx: &mut Context<Self>) {
        if self.push_busy() {
            return;
        }
        self.request(TopologyRequest::PushTest(endpoint), cx);
    }

    /// Plain metadata under a device; status uses `chrome::notice_line`.
    fn push_note(&self, text: impl Into<SharedString>, color: u32) -> Div {
        div()
            .text_size(px(scale::META))
            .text_color(rgb(color))
            .child(text.into())
    }

    pub(in crate::ui) fn render_push_devices(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.push_busy();
        let topology = &self.view.topology;
        let devices = topology.push_devices().cloned();
        let tested = topology.push_test.ready().cloned();
        let testing = topology
            .push_test
            .status()
            .filter(|status| status.loading)
            .and_then(|status| match status.request {
                TopologyRequest::PushTest(endpoint) => Some(endpoint.clone()),
                _ => None,
            });
        let refresh = self
            .quiet_button("push-refresh", "Refresh", IconName::Redo, !busy)
            .debug_selector(|| "push-refresh".into())
            .when(!busy, |d| {
                d.on_click(cx.listener(|this, _, _, cx| this.refresh_push_devices(cx)))
            });
        let body = match devices {
            None if busy => div().child(chrome::notice_line(
                "Reading devices…",
                chrome::Tone::Loading,
                p,
            )),
            None => div().child(self.push_note("Not read yet.", p.muted)),
            Some(devices) if devices.devices.is_empty() => div().child(self.push_note(
                "No phone has turned notifications on yet. Open a pairing link on the phone, add it to the home screen, then turn notifications on in its settings.",
                p.muted,
            )),
            Some(devices) => div().flex().flex_col().gap_3().children(
                devices.devices.into_iter().enumerate().map(|(ix, device)| {
                    let result = tested
                        .as_ref()
                        .filter(|tested| tested.endpoint == device.endpoint);
                    let sending = testing.as_deref() == Some(device.endpoint.as_str());
                    self.render_push_device(ix, device, result, sending, busy, cx)
                }),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(body)
            .child(self.feature_message("push-test"))
            .child(self.feature_message("push-devices"))
            .child(div().flex().child(refresh))
    }

    fn render_push_device(
        &self,
        ix: usize,
        device: Device,
        result: Option<&wks_native::topology::push::Tested>,
        sending: bool,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let problem = device.problem();
        let healthy = problem.is_none() && device.delivered > 0;
        let endpoint = device.endpoint.clone();
        div()
            .flex()
            .items_start()
            .gap_3()
            .debug_selector(move || format!("push-device-{ix}"))
            .child(div().pt_1().child(status_dot(if problem.is_some() {
                p.warning
            } else if healthy {
                p.success
            } else {
                p.disabled
            })))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(device.name()),
                    )
                    .child(self.push_note(
                        format!("{} · {}", service_label(&device.service), device.access()),
                        p.muted,
                    ))
                    .child(self.push_note(device.last_delivery(), p.muted))
                    .when_some(problem, |d, problem| {
                        d.child(chrome::notice_line(problem, chrome::Tone::Warning, p))
                    })
                    .when_some(result, |d, result| {
                        d.child(chrome::notice_line(
                            result.message.clone(),
                            if result.delivered {
                                chrome::Tone::Success
                            } else {
                                chrome::Tone::Error
                            },
                            p,
                        ))
                    }),
            )
            .child(
                self.button(
                    format!("push-test-{ix}"),
                    if sending {
                        "Sending…"
                    } else {
                        "Send test notification"
                    },
                    !busy && !device.revoked,
                )
                .debug_selector(move || format!("push-test-{ix}"))
                .when(!busy && !device.revoked, |d| {
                    d.on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.send_push_test(endpoint.clone(), cx)
                        }),
                    )
                }),
            )
    }
}
