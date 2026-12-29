//! One tab's page over CDP: finding an element, mouse and keys, pictures,
//! and what its console and network said.
use super::{
    cdp::{Cdp, Gone, Refused},
    keys::{self, Press},
    service::cut,
    sites, snapshot,
    world::{Tab, now_ms},
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Characters of one console entry.
const SAID: usize = 1_000;
/// How much of a page one picture shows, in CSS pixels.
pub(super) const TALLEST: f64 = 12_000.0;
/// The longest side of a picture: more is scaled down by whoever looks at it.
pub(super) const LONGEST: f64 = 1_568.0;
const LONGEST_WHOLE: f64 = 8_000.0;
/// Base64 of a PNG that is sent as a JPEG instead, and the most of any.
const PNG_LIMIT: usize = 1_500_000;
const LIMIT: usize = 5_000_000;

const SCRIPT: &str = "workspacer";

/// A tab, to talk to.
#[derive(Clone)]
pub(super) struct Page {
    pub cdp: Arc<Cdp>,
    pub session: String,
}

/// An element, as the action needs to know it.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Element {
    /// `<button>`, `<input type=date>`: for messages.
    pub tag: String,
    /// What people call it; may be empty.
    pub name: String,
    pub input_type: String,
    pub disabled: bool,
    pub editable: bool,
    /// What it holds is never repeated.
    pub secret: bool,
}
impl Element {
    /// `"Save"`, or `the <button>`.
    pub(super) fn called(&self) -> String {
        if self.name.is_empty() {
            format!("the {}", self.tag)
        } else {
            format!("\"{}\"", self.name)
        }
    }
}

/// Reads an [`Element`] of `this`, or of the focused one.
const DESCRIBE: &str = r"function () {
  const e = this.nodeType === 3 ? this.parentElement : this;
  const type = e.localName === 'input' ? e.type : '';
  const text = (t) => (t || '').replace(/\s+/g, ' ').trim().slice(0, 60);
  // A label may hold its own control, whose choices are not its name.
  const label = () => {
    const l = e.labels && e.labels[0] && e.labels[0].cloneNode(true);
    if (l) l.querySelectorAll('input, select, textarea, button').forEach((c) => c.remove());
    return l && l.textContent;
  };
  const secret = type === 'password' || /password|one-time-code|cc-(number|csc)/.test(e.autocomplete || '');
  const written = ['input', 'textarea', 'select'].includes(e.localName);
  const plain = ['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file'];
  return {
    tag: type ? `<input type=${type}>` : `<${e.localName}>`,
    name: text(e.getAttribute('aria-label')) || text(label()) ||
      text(e.placeholder) || (written || e.isContentEditable ? '' : text(e.innerText)) ||
      text(e.alt) || text(e.title) || text(e.name) || text(['submit', 'button', 'reset'].includes(type) ? e.value : ''),
    input_type: type,
    disabled: e.matches(':disabled') || !!e.closest('[aria-disabled=true]'),
    editable: e.isContentEditable || (e.localName === 'textarea' || (e.localName === 'input' && !plain.includes(type))) && !e.readOnly,
    secret,
  };
}";

/// Whether a click on `hit` is a click on `this`; else what is in the way.
const COVERS: &str = r"function (hit) {
  const up = (n) => n.assignedSlot || n.parentNode || n.host || null;
  for (let n = hit; n; n = up(n)) if (n === this) return '';
  const label = hit.nodeType === 1 && hit.closest && hit.closest('label');
  if (label && label.control === this) return '';
  // An icon that lets the mouse through, in the button that gets it.
  for (let n = this; n; n = up(n)) if (n === hit) return '';
  const e = hit.nodeType === 1 ? hit : hit.parentElement;
  if (!e) return 'something else';
  const id = e.id ? '#' + e.id : '';
  const text = (e.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 40);
  return `<${e.localName}${id}>` + (text ? ` \'${text}\'` : '');
}";

/// Puts the caret at the end, or selects all that is written.
const SELECT: &str = r"function (all) {
  this.focus();
  if (typeof this.select === 'function' && this.localName !== 'select') {
    if (all) this.select();
    else try { this.setSelectionRange(this.value.length, this.value.length); } catch (_) {}
    return;
  }
  const range = this.ownerDocument.createRange();
  range.selectNodeContents(this);
  if (!all) range.collapse(false);
  const selection = this.ownerDocument.getSelection();
  selection.removeAllRanges();
  selection.addRange(range);
}";

/// Sets a control that has no text to type into, as the browser would.
const SET_VALUE: &str = r"function (value) {
  const proto = this.ownerDocument.defaultView.HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(proto, 'value').set.call(this, value);
  this.dispatchEvent(new Event('input', { bubbles: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return this.value === '' && value !== '' ? 'refused' : '';
}";

const CHOOSE: &str = r"function (wanted) {
  if (this.localName !== 'select') return { error: 'the page made this list itself. Click it, take a snapshot, and click the choice' };
  const same = (a, b) => (a || '').replace(/\s+/g, ' ').trim() === b.trim();
  const options = [...this.options];
  const found = options.find((o) => o.value === wanted) || options.find((o) => same(o.label, wanted) || same(o.text, wanted));
  if (!found) return { options: options.slice(0, 40).map((o) => o.label || o.text) };
  if (found.disabled) return { error: 'that choice is disabled' };
  if (this.multiple) found.selected = true; else this.value = found.value, found.selected = true;
  this.dispatchEvent(new Event('input', { bubbles: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return { label: found.label || found.text };
}";

fn stale(node: u64) -> anyhow::Error {
    anyhow!("e{node} is not on the page any more. Take a new snapshot and use a ref from it.")
}

/// Chromium's words for an element that is gone, in ours.
fn about(node: u64, error: anyhow::Error) -> anyhow::Error {
    let Some(Refused(text)) = error.downcast_ref::<Refused>() else {
        return error;
    };
    let text = text.to_ascii_lowercase();
    if text.contains("layout object") || text.contains("compute") {
        return anyhow!(
            "e{node} is not visible, so it cannot be used. Something else may have to be opened first; take a new snapshot."
        );
    }
    if text.contains("node") || text.contains("context") || text.contains("object") {
        return stale(node);
    }
    error
}

/// The middle of the first part of `quads` that is in the viewport.
fn middle(quads: &Value, width: f64, height: f64) -> Option<(f64, f64)> {
    quads["quads"].as_array()?.iter().find_map(|quad| {
        let points: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
        if points.len() != 8 {
            return None;
        }
        let side = |axis: usize, limit: f64| {
            let along = || points.iter().skip(axis).step_by(2).copied();
            let from = along().fold(f64::INFINITY, f64::min).max(0.0);
            let to = along().fold(f64::NEG_INFINITY, f64::max).min(limit);
            (to - from >= 1.0).then_some((from + to) / 2.0)
        };
        Some((side(0, width)?, side(1, height)?))
    })
}

impl Page {
    pub(super) async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.cdp.call(&self.session, method, params).await
    }

    /// A script's value, once a promise it gives is settled. `limit` covers
    /// each part.
    pub(super) async fn evaluate(&self, expression: &str, limit: Duration) -> Result<Value> {
        let call = |method: &'static str, params: Value| {
            self.cdp.call_within(&self.session, method, params, limit)
        };
        // As in a console: `await` works, and `let` can be said again.
        let mut result = call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "awaitPromise": true,
                "replMode": true,
                "timeout": 10_000,
                "objectGroup": SCRIPT,
            }),
        )
        .await?;
        // An object is only named there; ask for what is in it.
        if result.get("exceptionDetails").is_none()
            && let Some(object) = result["result"]["objectId"].as_str().map(str::to_owned)
        {
            let promise = result["result"]["subtype"] == "promise";
            result = if promise {
                call(
                    "Runtime.awaitPromise",
                    json!({"promiseObjectId": object, "returnByValue": true}),
                )
                .await
            } else {
                call(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object,
                        "functionDeclaration": "function () { return this; }",
                        "returnByValue": true,
                    }),
                )
                .await
            }
            .map_err(|error| match error.downcast_ref::<Refused>() {
                Some(_) => anyhow!(
                    "The script's value cannot be given back. Return plain values: text, numbers, lists or objects of them."
                ),
                None => error,
            })?;
            self.cdp.notify(
                &self.session,
                "Runtime.releaseObjectGroup",
                json!({"objectGroup": SCRIPT}),
            );
        }
        answer(result)
    }

    async fn resolve(&self, node: u64) -> Result<String> {
        let found = self
            .call("DOM.resolveNode", json!({"backendNodeId": node}))
            .await
            .map_err(|error| about(node, error))?;
        Ok(found["object"]["objectId"]
            .as_str()
            .context("the element cannot be used")?
            .to_owned())
    }

    async fn on(&self, node: u64, function: &str, arguments: Value) -> Result<Value> {
        let object = self.resolve(node).await?;
        let result = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object,
                    "functionDeclaration": function,
                    "arguments": arguments,
                    "returnByValue": true,
                    "userGesture": true,
                }),
            )
            .await;
        self.cdp.notify(
            &self.session,
            "Runtime.releaseObject",
            json!({"objectId": object}),
        );
        answer(result.map_err(|error| about(node, error))?)
    }

    /// Whether the element is still a part of the page.
    pub(super) async fn has(&self, node: u64) -> bool {
        let there = self.on(node, "function () { return this.isConnected; }", json!([]));
        !matches!(there.await, Ok(Value::Bool(false)) | Err(_))
    }

    pub(super) async fn describe(&self, node: u64) -> Result<Element> {
        Ok(element(&self.on(node, DESCRIBE, json!([])).await?))
    }

    /// The element that has the keyboard.
    pub(super) async fn focused(&self) -> Result<Element> {
        let deepest = format!(
            "(() => {{ let e = document.activeElement; for (;;) {{ const inner = (e && e.shadowRoot && e.shadowRoot.activeElement) || (() => {{ try {{ return e && e.contentDocument && e.contentDocument.activeElement; }} catch (_) {{ return null; }} }})(); if (!inner) break; e = inner; }} return e ? ({DESCRIBE}).call(e) : {{}}; }})()"
        );
        Ok(element(
            &self.evaluate(&deepest, Duration::from_secs(5)).await?,
        ))
    }

    /// Where to point the mouse for `node`, scrolled into view and with
    /// nothing in the way. A page may still be moving, so a covered element
    /// is looked at a few times.
    pub(super) async fn point(&self, node: u64) -> Result<(f64, f64)> {
        let mut covered = String::new();
        for wait in [0, 60, 150, 300] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let at = self.place(node).await?;
            covered = self.covering(node, at).await?;
            if covered.is_empty() {
                return Ok(at);
            }
        }
        bail!(
            "e{node} is covered by {covered}, so a click would go there. Close or move that first, then take a new snapshot."
        )
    }

    /// The middle of the visible part of `node`, scrolled into view. A page
    /// being laid out may have none for a moment.
    pub(super) async fn place(&self, node: u64) -> Result<(f64, f64)> {
        for wait in [50, 150, 300] {
            if let Some(at) = self.visible(node).await? {
                return Ok(at);
            }
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        self.visible(node).await?.ok_or_else(|| {
            anyhow!(
                "e{node} has no visible area on the page, so it cannot be used. Take a new snapshot."
            )
        })
    }

    async fn visible(&self, node: u64) -> Result<Option<(f64, f64)>> {
        self.call("DOM.scrollIntoViewIfNeeded", json!({"backendNodeId": node}))
            .await
            .map_err(|error| about(node, error))?;
        let (quads, metrics) = tokio::try_join!(
            self.call("DOM.getContentQuads", json!({"backendNodeId": node})),
            self.call("Page.getLayoutMetrics", json!({})),
        )
        .map_err(|error| about(node, error))?;
        let view = &metrics["cssLayoutViewport"];
        let side = |name: &str| view[name].as_f64().unwrap_or(f64::INFINITY);
        Ok(middle(&quads, side("clientWidth"), side("clientHeight")))
    }

    /// What is on top of `node` at `at`; empty when it is `node` itself.
    async fn covering(&self, node: u64, at: (f64, f64)) -> Result<String> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        let scrolled = |name: &str| {
            metrics["cssLayoutViewport"][name]
                .as_f64()
                .unwrap_or_default()
        };
        // This call counts from the top of the document.
        let hit = self
            .call(
                "DOM.getNodeForLocation",
                json!({
                    "x": (at.0 + scrolled("pageX")) as i64,
                    "y": (at.1 + scrolled("pageY")) as i64,
                }),
            )
            .await;
        let Some(hit) = hit
            .ok()
            .and_then(|hit| hit["backendNodeId"].as_u64())
            .filter(|hit| *hit != node)
        else {
            return Ok(String::new());
        };
        let object = self.resolve(hit).await?;
        match self.on(node, COVERS, json!([{"objectId": object}])).await {
            Ok(covered) => Ok(covered.as_str().unwrap_or_default().to_owned()),
            // Of two frames, so neither is in the other. A frame's own page
            // is what a click on the frame is for.
            Err(_) => {
                let element = self.describe(node).await?;
                Ok(if element.tag == "<iframe>" {
                    String::new()
                } else {
                    self.describe(hit).await?.called()
                })
            }
        }
    }

    pub(super) async fn mouse(&self, at: (f64, f64), presses: u32) -> Result<()> {
        let event = |kind: &str, count: u32| {
            json!({
                "type": kind,
                "x": at.0,
                "y": at.1,
                "button": if count == 0 { "none" } else { "left" },
                "buttons": u32::from(kind == "mousePressed"),
                "clickCount": count,
            })
        };
        let mut events = vec![event("mouseMoved", 0)];
        for count in 1..=presses {
            events.push(event("mousePressed", count));
            events.push(event("mouseReleased", count));
        }
        self.send("Input.dispatchMouseEvent", events).await
    }

    pub(super) async fn wheel(&self, at: (f64, f64), dy: f64) -> Result<()> {
        let event = json!({"type": "mouseWheel", "x": at.0, "y": at.1, "deltaX": 0, "deltaY": dy});
        self.send("Input.dispatchMouseEvent", vec![event]).await
    }

    pub(super) async fn press(&self, press: &Press) -> Result<()> {
        self.send("Input.dispatchKeyEvent", keys::events(press).into())
            .await
    }

    /// Send input and wait until the page has handled the last of it, which
    /// is when Chromium answers. A page kept busy, or one that is being left,
    /// is not waited for long.
    async fn send(&self, method: &str, mut events: Vec<Value>) -> Result<()> {
        let Some(last) = events.pop() else {
            return Ok(());
        };
        for event in events {
            self.cdp.notify(&self.session, method, event);
        }
        let handled = self
            .cdp
            .call_within(&self.session, method, last, Duration::from_secs(2))
            .await;
        match handled {
            Err(error) if error.is::<Gone>() => Err(error),
            _ => Ok(()),
        }
    }

    /// Focus `node` and write `text`, over what is there with `clear`.
    pub(super) async fn write(
        &self,
        node: u64,
        element: &Element,
        text: &str,
        clear: bool,
    ) -> Result<()> {
        let by_value = matches!(
            element.input_type.as_str(),
            "date" | "time" | "datetime-local" | "month" | "week" | "color" | "range"
        );
        if by_value {
            let refused = self.on(node, SET_VALUE, json!([{"value": text}])).await?;
            if refused == "refused" {
                bail!(
                    "{} does not take that. Write it as HTML does: 2026-01-31 for a date, 13:45 for a time, 2026-01-31T13:45 for both.",
                    element.tag
                );
            }
            return Ok(());
        }
        self.call("DOM.focus", json!({"backendNodeId": node}))
            .await
            .map_err(|error| about(node, error))?;
        self.on(node, SELECT, json!([{"value": clear}])).await?;
        if !text.is_empty() {
            self.call("Input.insertText", json!({"text": text})).await?;
        } else if clear {
            self.press(&keys::parse("Backspace")?).await?;
        }
        Ok(())
    }

    /// Choose an option by its value or its words; its words.
    pub(super) async fn choose(&self, node: u64, wanted: &str) -> Result<String> {
        let chosen = self.on(node, CHOOSE, json!([{"value": wanted}])).await?;
        if let Some(label) = chosen["label"].as_str() {
            return Ok(cut(label, 60));
        }
        if let Some(error) = chosen["error"].as_str() {
            bail!("e{node} cannot be set: {error}.");
        }
        let options: Vec<&str> = chosen["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        bail!(
            "e{node} has no such choice. Its choices are: {}.",
            options.join(", ")
        )
    }

    /// Whether `text` is on the page, in any of its own frames.
    pub(super) async fn shows(&self, text: &str) -> Result<bool> {
        let script = format!(
            r"(() => {{
              const wanted = {}.replace(/\s+/g, ' ').trim().toLowerCase();
              const look = (doc) => {{
                if (!doc || !doc.body) return false;
                if (doc.body.innerText.replace(/\s+/g, ' ').toLowerCase().includes(wanted)) return true;
                return [...doc.querySelectorAll('iframe')].some((f) => {{ try {{ return look(f.contentDocument); }} catch (_) {{ return false; }} }});
              }};
              return look(document);
            }})()",
            json!(text)
        );
        match self.evaluate(&script, Duration::from_secs(5)).await {
            Ok(found) => Ok(found == true),
            Err(error) if error.is::<Gone>() => Err(error),
            // Between two pages there is nothing to look at.
            Err(_) => Ok(false),
        }
    }

    pub(super) async fn snapshot(&self, url: &str) -> Result<snapshot::Snapshot> {
        fn inner(tree: &Value, out: &mut Vec<String>) {
            for child in tree["childFrames"].as_array().into_iter().flatten() {
                out.extend(child["frame"]["id"].as_str().map(str::to_owned));
                inner(child, out);
            }
        }
        let nodes = |mut tree: Value| match tree["nodes"].take() {
            Value::Array(nodes) => nodes,
            _ => Vec::new(),
        };
        let (tree, page) = tokio::try_join!(
            self.call("Page.getFrameTree", json!({})),
            self.call("Accessibility.getFullAXTree", json!({})),
        )?;
        let mut frames = vec![snapshot::Frame {
            owner: None,
            nodes: nodes(page),
        }];
        let mut ids = Vec::new();
        inner(&tree["frameTree"], &mut ids);
        for id in ids.into_iter().take(50) {
            // A frame can go while we look.
            let Ok((owner, tree)) = tokio::try_join!(
                self.call("DOM.getFrameOwner", json!({"frameId": id})),
                self.call("Accessibility.getFullAXTree", json!({"frameId": id})),
            ) else {
                continue;
            };
            frames.push(snapshot::Frame {
                owner: owner["backendNodeId"].as_u64(),
                nodes: nodes(tree),
            });
        }
        Ok(snapshot::format(&frames, url))
    }

    /// A picture of the viewport, the whole page, or one element, in CSS
    /// pixels whatever the device scale.
    pub(super) async fn screenshot(&self, whole: bool, node: Option<u64>) -> Result<Picture> {
        if let Some(node) = node {
            self.place(node).await?;
        }
        let window = self
            .evaluate(
                "[innerWidth, innerHeight, devicePixelRatio]",
                Duration::from_secs(5),
            )
            .await?;
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        let view = &metrics["cssLayoutViewport"];
        let number = |value: &Value| value.as_f64().unwrap_or_default();
        let (left, top) = (number(&view["pageX"]), number(&view["pageY"]));
        let (x, y, width, height) = if let Some(node) = node {
            let boxed = self
                .call("DOM.getBoxModel", json!({"backendNodeId": node}))
                .await
                .map_err(|error| about(node, error))?;
            let border: Vec<f64> = boxed["model"]["border"]
                .as_array()
                .into_iter()
                .flatten()
                .map(number)
                .collect();
            let along = |axis: usize| border.iter().skip(axis).step_by(2).copied();
            let low = |axis| along(axis).fold(f64::INFINITY, f64::min);
            let high = |axis| along(axis).fold(f64::NEG_INFINITY, f64::max);
            (
                low(0) + left,
                low(1) + top,
                high(0) - low(0),
                high(1) - low(1),
            )
        } else if whole {
            let content = &metrics["cssContentSize"];
            (
                0.0,
                0.0,
                number(&content["width"]),
                number(&content["height"]),
            )
        } else {
            // With its scroll bars, as it looks.
            (left, top, number(&window[0]), number(&window[1]))
        };
        if !(width >= 1.0 && height >= 1.0) {
            bail!("There is nothing to take a picture of there.");
        }
        let density = window[2]
            .as_f64()
            .filter(|ratio| *ratio > 0.0)
            .unwrap_or(1.0);
        let longest = if whole { LONGEST_WHOLE } else { LONGEST };
        let beyond = whole || node.is_some();
        self.capture((x, y, width, height), beyond, longest, density)
            .await
    }

    /// A picture of a part of the page, in CSS pixels from its top left.
    pub(super) async fn capture(
        &self,
        (x, y, width, height): (f64, f64, f64, f64),
        beyond: bool,
        longest: f64,
        density: f64,
    ) -> Result<Picture> {
        let full = height;
        let (width, height) = (width.min(TALLEST), height.min(TALLEST));
        let shrink = (longest / width.max(height)).min(1.0);
        let take = |format: &'static str, quality: u32, shrink: f64| {
            let mut params = json!({
                "format": format,
                "captureBeyondViewport": beyond,
                "clip": {"x": x, "y": y, "width": width, "height": height, "scale": shrink / density},
            });
            if format == "jpeg" {
                params["quality"] = json!(quality);
            }
            async move {
                let mut taken = self.call("Page.captureScreenshot", params).await?;
                match taken["data"].take() {
                    Value::String(data) => Ok(Picture {
                        mime: if format == "png" {
                            "image/png"
                        } else {
                            "image/jpeg"
                        },
                        data,
                        width: (width * shrink).round() as u32,
                        height: (height * shrink).round() as u32,
                        cut: full > TALLEST,
                    }),
                    _ => Err(anyhow!("The browser gave no picture. Try again.")),
                }
            }
        };
        let picture = take("png", 0, shrink).await?;
        if picture.data.len() <= PNG_LIMIT {
            return Ok(picture);
        }
        for (quality, shrink) in [(80, shrink), (60, shrink), (60, shrink / 2.0)] {
            let picture = take("jpeg", quality, shrink).await?;
            if picture.data.len() <= LIMIT {
                return Ok(picture);
            }
        }
        bail!("The picture is too large. Take one of the viewport, or of one element with `ref`.")
    }
}

pub(super) struct Picture {
    pub mime: &'static str,
    /// Base64.
    pub data: String,
    pub width: u32,
    pub height: u32,
    pub cut: bool,
}

fn element(value: &Value) -> Element {
    let text = |name: &str| value[name].as_str().unwrap_or_default().to_owned();
    Element {
        tag: text("tag"),
        name: text("name"),
        input_type: text("input_type"),
        disabled: value["disabled"] == true,
        editable: value["editable"] == true,
        secret: value["secret"] == true,
    }
}

/// The value of a script's result, or what it threw.
pub(super) fn answer(mut result: Value) -> Result<Value> {
    if let Some(thrown) = result.get("exceptionDetails") {
        let said = thrown["exception"]["description"]
            .as_str()
            .or_else(|| thrown["exception"]["value"].as_str())
            .or_else(|| thrown["text"].as_str())
            .unwrap_or("an error");
        bail!("The script failed: {}", cut(said, 2_000));
    }
    let result = result["result"].take();
    if let Some(value) = result.get("value") {
        return Ok(value.clone());
    }
    // NaN, Infinity, -0 and big integers have no JSON.
    Ok(result["unserializableValue"].clone())
}

// ---- What the page said ----

/// A script's value as the console would print it.
fn printed(object: &Value) -> String {
    match &object["value"] {
        Value::String(text) => text.clone(),
        Value::Null => {
            if let Some(properties) = object["preview"]["properties"].as_array() {
                let list = object["subtype"] == "array";
                let inside: Vec<String> = properties
                    .iter()
                    .map(|property| {
                        let value = property["value"].as_str().unwrap_or("…");
                        if list {
                            value.to_owned()
                        } else {
                            format!("{}: {value}", property["name"].as_str().unwrap_or_default())
                        }
                    })
                    .collect();
                let more = if object["preview"]["overflow"] == true {
                    ", …"
                } else {
                    ""
                };
                let (open, close) = if list { ("[", "]") } else { ("{", "}") };
                return format!("{open}{}{more}{close}", inside.join(", "));
            }
            object["description"]
                .as_str()
                .or_else(|| object["unserializableValue"].as_str())
                .or_else(|| object["subtype"].as_str())
                .or_else(|| object["type"].as_str())
                .unwrap_or_default()
                .to_owned()
        }
        other => other.to_string(),
    }
}

pub(super) fn console_entry(method: &str, params: &Value) -> Option<Value> {
    let (level, text, source) = match method {
        "Runtime.consoleAPICalled" => {
            let level = match params["type"].as_str().unwrap_or("log") {
                "warning" => "warn",
                "assert" => "error",
                level @ ("error" | "info" | "debug") => level,
                _ => "log",
            };
            let text = params["args"]
                .as_array()?
                .iter()
                .map(printed)
                .collect::<Vec<_>>()
                .join(" ");
            (level, text, &params["stackTrace"]["callFrames"][0])
        }
        "Runtime.exceptionThrown" => {
            let thrown = &params["exceptionDetails"];
            let text = thrown["exception"]["description"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{} {}",
                        thrown["text"].as_str().unwrap_or_default(),
                        printed(&thrown["exception"])
                    )
                });
            ("error", text, thrown)
        }
        _ => {
            let entry = &params["entry"];
            let level = match entry["level"].as_str()? {
                "warning" => "warn",
                "verbose" => return None,
                level @ ("error" | "info") => level,
                _ => "log",
            };
            (level, entry["text"].as_str()?.to_owned(), entry)
        }
    };
    let mut entry = json!({"at": now_ms(), "level": level, "text": cut(&text, SAID)});
    if let Some(url) = source["url"].as_str().filter(|url| !url.is_empty()) {
        // Chromium counts lines from nothing.
        entry["url"] = json!(cut(&sites::shown(url), 300));
        if let Some(line) = source["lineNumber"].as_u64() {
            entry["line"] = json!(line + 1);
        }
    }
    Some(entry)
}

/// Chromium's own name for a request, kept in its entry until it is read.
pub(super) const REQUEST: &str = "request";

fn entry<'a>(tab: &'a mut Tab, params: &Value) -> Option<&'a mut Value> {
    tab.network
        .entries
        .iter_mut()
        .rev()
        .find(|entry| entry[REQUEST] == params["requestId"])
}

pub(super) fn request_sent(tab: &mut Tab, params: &Value) {
    // A redirect ends the request before it, under the same name.
    if let Some(answer) = params.get("redirectResponse")
        && let Some(entry) = entry(tab, params)
    {
        entry["status"] = answer["status"].clone();
        entry[REQUEST] = Value::Null;
    }
    let url = params["request"]["url"].as_str().unwrap_or_default();
    if url.starts_with("data:") {
        return;
    }
    let kind = params["type"].as_str().unwrap_or("Other");
    if matches!(kind, "XHR" | "Fetch")
        && let Some(id) = params["requestId"].as_str()
    {
        tab.requests.insert(id.to_owned(), Instant::now());
    }
    tab.network.push(json!({
        REQUEST: params["requestId"],
        "at": now_ms(),
        "method": params["request"]["method"],
        "url": cut(&sites::shown(url), SAID),
        "type": kind.to_ascii_lowercase(),
    }));
}

pub(super) fn response_received(tab: &mut Tab, params: &Value) {
    if let Some(entry) = entry(tab, params) {
        entry["status"] = params["response"]["status"].clone();
        entry["mimeType"] = params["response"]["mimeType"].clone();
    }
}

pub(super) fn request_ended(tab: &mut Tab, params: &Value) {
    if let Some(id) = params["requestId"].as_str() {
        tab.requests.remove(id);
    }
    if let Some(entry) = entry(tab, params) {
        if let Some(at) = entry["at"].as_i64() {
            entry["ms"] = json!((now_ms() - at).max(0));
        }
        if let Some(error) = params["errorText"].as_str() {
            entry["error"] = json!(error);
        }
    }
}

/// The scripts' requests since `from` that the server refused or that failed,
/// in words; a page often says less.
pub(super) fn failures(tab: &Tab, from: i64) -> Option<String> {
    let failed: Vec<String> = tab
        .network
        .entries
        .iter()
        .filter(|entry| entry["at"].as_i64().is_some_and(|at| at >= from))
        .filter(|entry| matches!(entry["type"].as_str(), Some("xhr" | "fetch")))
        .filter_map(|entry| {
            let status = entry["status"].as_u64().filter(|status| *status >= 400);
            let error = entry["error"].as_str().filter(|e| *e != "net::ERR_ABORTED");
            let why = status.map(|s| s.to_string()).or(error.map(str::to_owned))?;
            let text = |key: &str| entry[key].as_str().unwrap_or_default();
            Some(format!("{} {} ({why})", text("method"), text("url")))
        })
        .collect();
    let first = super::service::cut(failed.first()?, 200);
    let more = match failed.len() {
        1 => String::new(),
        count => format!(" and {} more", count - 1),
    };
    Some(format!(
        "A request failed: {first}{more}. See the page's logs."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mouse_goes_to_the_middle_of_what_is_visible() {
        let quads = json!({"quads": [
            [0, 0, 0, 0, 0, 0, 0, 0],
            [-50, 10, 50, 10, 50, 30, -50, 30],
        ]});
        assert_eq!(middle(&quads, 100.0, 100.0), Some((25.0, 20.0)));
        let below = json!({"quads": [[0, 200, 50, 200, 50, 230, 0, 230]]});
        assert_eq!(middle(&below, 100.0, 100.0), None);
        assert_eq!(middle(&json!({"quads": []}), 100.0, 100.0), None);
    }

    #[test]
    fn console_entries_read_as_the_console_prints_them() {
        let entry = console_entry(
            "Runtime.consoleAPICalled",
            &json!({"type": "warning", "args": [
                {"type": "string", "value": "count"},
                {"type": "number", "value": 3},
                {"type": "object", "preview": {"overflow": true, "properties": [
                    {"name": "a", "value": "1"}]}},
                {"type": "object", "subtype": "array", "preview": {"overflow": false, "properties": [
                    {"name": "0", "value": "x"}, {"name": "1", "value": "y"}]}},
                {"type": "undefined"},
                {"type": "object", "subtype": "null", "value": null},
            ], "stackTrace": {"callFrames": [
                {"url": "http://me:secret@localhost/a.js", "lineNumber": 4}]}}),
        )
        .unwrap();
        assert_eq!(entry["level"], "warn");
        assert_eq!(entry["text"], "count 3 {a: 1, …} [x, y] undefined null");
        assert_eq!(entry["url"], "http://localhost/a.js");
        assert_eq!(entry["line"], 5);
        let entry = console_entry(
            "Runtime.exceptionThrown",
            &json!({"exceptionDetails": {"text": "Uncaught", "url": "http://localhost/a.js",
                "lineNumber": 0, "exception": {"description": "TypeError: no\n    at a.js:1"}}}),
        )
        .unwrap();
        assert_eq!(entry["text"], "TypeError: no\n    at a.js:1");
        assert_eq!(entry["line"], 1);
    }

    #[test]
    fn a_request_is_one_entry_from_start_to_end() {
        let mut tab = Tab::new("t1".into(), "t".into(), "s".into(), String::new());
        let sent = json!({"requestId": "1", "type": "Fetch",
            "request": {"method": "GET", "url": "http://localhost/api"}});
        request_sent(&mut tab, &sent);
        assert_eq!(tab.requests.len(), 1);
        response_received(
            &mut tab,
            &json!({"requestId": "1", "response": {"status": 404, "mimeType": "text/plain"}}),
        );
        request_ended(&mut tab, &json!({"requestId": "1"}));
        assert!(tab.requests.is_empty());
        assert_eq!(tab.network.entries.len(), 1);
        let entry = &tab.network.entries[0];
        assert_eq!(
            (&entry["status"], &entry["type"]),
            (&json!(404), &json!("fetch"))
        );
        assert!(entry["ms"].is_i64());
    }

    #[test]
    fn a_thrown_error_is_the_scripts_and_undefined_is_null() {
        let error = answer(json!({"result": {}, "exceptionDetails": {
            "exception": {"description": "ReferenceError: x is not defined"}}}))
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "The script failed: ReferenceError: x is not defined"
        );
        assert_eq!(
            answer(json!({"result": {"type": "undefined"}})).unwrap(),
            Value::Null
        );
        assert_eq!(
            answer(json!({"result": {"type": "number", "unserializableValue": "NaN"}})).unwrap(),
            json!("NaN")
        );
    }
}
