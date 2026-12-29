//! What the user points at on a page, for them to show an agent: the element
//! at a point, how to find it again, some of its HTML, and a picture of it.
//!
//! All of it is what a page says, so it is bounded, on one line each, and
//! read in a world of our own that the page's scripts cannot change. What is
//! written in a password field is never in it, nor in a picture.
use super::{
    page::{LONGEST, Page, answer},
    service::{Browsers, cut},
};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

/// Our script world, and the names of what it holds.
const WORLD: &str = "workspacer-pick";
/// Characters of HTML. The script stops there but closes its tags.
const HTML: usize = 2_000;
const HTML_CLOSED: usize = HTML + 1_000;
const SELECTOR: usize = 400;
const LABEL: usize = 80;
const ADDRESS: usize = 300;
/// CSS pixels of the page around the element in its picture.
const MARGIN: f64 = 8.0;

/// Runs in every document, in our world: what was last typed into each
/// password field, which stays one when the page shows it in letters, draws
/// another field in its place, or takes it away. It never leaves the page.
const REMEMBER: &str = r"(() => {
  const written = globalThis.written = new Map();
  const hear = (event) => {
    const e = event.composedPath()[0];
    if (e && e.localName === 'input' && (e.type === 'password' || written.has(e))) written.set(e, e.value);
  };
  addEventListener('beforeinput', hear, true);
  addEventListener('input', hear, true);
})()";

/// The parameters that put [`REMEMBER`] in a tab's documents.
pub(super) fn remember() -> Value {
    json!({"source": REMEMBER, "worldName": WORLD, "runImmediately": true})
}

/// The element a pick at `this` is about: not a text, nor a line of an icon.
const ELEMENT: &str = r"function () {
  let e = this.nodeType === 9 ? this.documentElement : this.nodeType === 1 ? this : this.parentElement || this.getRootNode().host;
  while (e && e.ownerSVGElement) e = e.ownerSVGElement;
  return e;
}";

/// What is told of `this`; with `full` false only what it is called.
const TELL: &str = r#"function (full, htmlLimit, margin) {
  const line = (text, limit) => {
    const flat = String(text ?? '').replace(/[\s\p{C}]+/gu, ' ').trim();
    // Half of a character cut in two is no text.
    return (flat.length > limit ? flat.slice(0, limit) + '…' : flat).replace(/\p{Cs}/gu, '');
  };
  const doc = this.ownerDocument, view = doc.defaultView;
  const label = (e) => line(e.localName + (e.id ? '#' + e.id : [...e.classList].slice(0, 2).map((c) => '.' + c).join('')), 80);
  if (!full) return { label: label(this) };

  // Fields whose contents are nobody's business, whatever type they have at
  // the moment: a password that is shown is still one.
  const PRIVATE = /pass-?\s?(word|wd|phrase|code)|pwd|one-?\s?time|\botp\b|secret|token|api-?\s?key|\bpin\b|cvc|cvv|cc-(number|csc)|card-?\s?number/i;
  const written = globalThis.written || new Map();
  const passwords = new Set([...written.values()].filter((value) => value));
  const isPrivate = (e) => (e.localName === 'input' || e.localName === 'textarea') &&
    (e.type === 'password' || written.has(e) || passwords.has(e.value) || PRIVATE.test([e.getAttribute('autocomplete'), e.name, e.id, e.placeholder,
      e.getAttribute('aria-label'), ...[...(e.labels || [])].map((l) => l.textContent.slice(0, 200))].join(' ')));
  const fields = [];
  const look = (root, inside) => {
    for (const e of root.querySelectorAll('*')) {
      if (isPrivate(e) && e.value) fields.push([e, inside]);
      if (e.shadowRoot) look(e.shadowRoot, inside);
      if (e.localName === 'iframe' || e.localName === 'frame') {
        let inner = null;
        try { inner = e.contentDocument; } catch (_) {}
        if (inner) look(inner, inside || e);
      }
    }
  };
  look(doc, null);
  const typed = [...new Set([...passwords, ...fields.map(([e]) => e.value)])].sort((a, b) => b.length - a.length);
  // A page may repeat what was typed. A short one is only known for sure
  // where it stands alone.
  const hide = (text) => {
    text = String(text ?? '');
    if (typed.includes(text.trim())) return '[hidden]';
    for (const word of typed) if (word.length >= 4) text = text.split(word).join('[hidden]');
    return text;
  };

  const step = (e) => {
    for (const name of ['data-testid', 'data-test', 'data-cy']) {
      const value = e.getAttribute(name);
      if (value && value.length <= 60) return `[${name}="${CSS.escape(value)}"]`;
    }
    if (e.id && e.id.length <= 60) return '#' + CSS.escape(e.id);
    const alike = e.parentNode ? [...e.parentNode.children].filter((c) => c.localName === e.localName) : [];
    return CSS.escape(e.localName) +
      [...e.classList].filter((c) => c.length <= 40).slice(0, 2).map((c) => '.' + CSS.escape(c)).join('') +
      (alike.length > 1 ? `:nth-of-type(${alike.indexOf(e) + 1})` : '');
  };
  const root = this.getRootNode();
  let selector = '';
  for (let e = this; e; e = e.parentElement) {
    selector = step(e) + (selector ? ' > ' + selector : '');
    try { if (root.querySelectorAll(selector).length === 1) break; } catch (_) { break; }
  }

  const escaped = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const LEFT_OUT = ['script', 'style', 'noscript', 'template', 'link', 'meta'];
  const EMPTY = ['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'source', 'track', 'wbr'];
  let html = '', full_up = false;
  const room = () => { if (html.length >= htmlLimit && !full_up) { full_up = true; html += '…'; } return !full_up; };
  const write = (node, depth) => {
    if (!room()) return;
    if (node.nodeType === 3) {
      const text = line(hide(node.data), 300);
      if (text) html += escaped(text);
      return;
    }
    if (node.nodeType !== 1 || LEFT_OUT.includes(node.localName)) return;
    const tag = line(node.localName, 40);
    html += '<' + tag;
    for (const { name, value } of [...node.attributes].slice(0, 20)) {
      if (/^(on|nonce$|srcdoc$)/.test(name)) continue;
      if (name === 'value' && (isPrivate(node) || node.type === 'hidden')) continue;
      const said = /^\s*data:/i.test(value) ? 'data:…' : line(hide(value), 120);
      html += ` ${line(name, 40)}` + (said ? `="${escaped(said)}"` : '');
      if (!room()) break;
    }
    html += '>';
    if (EMPTY.includes(node.localName)) return;
    if (node.localName === 'svg' || depth >= 8) html += node.childNodes.length ? '…' : '';
    else if (!(node.localName === 'textarea' && isPrivate(node))) {
      for (const child of (node.shadowRoot || node).childNodes) {
        if (full_up) break;
        write(child, depth + 1);
      }
    }
    html += `</${tag}>`;
  };
  write(this, 0);

  // Whether a picture of it would show one of those in letters.
  const at = this.getBoundingClientRect();
  const over = (r) => r.width > 0 && r.height > 0 && r.right > at.left - margin && r.left < at.right + margin &&
    r.bottom > at.top - margin && r.top < at.bottom + margin;
  const readable = (e) => e.type !== 'password' && (e.ownerDocument.defaultView.getComputedStyle(e).webkitTextSecurity || 'none') === 'none';
  const said = typed.length ? this.innerText || '' : '';
  const shows = fields.some(([e, inside]) => readable(e) && over((inside || e).getBoundingClientRect())) ||
    typed.some((word) => word.length >= 4 && said.includes(word));

  return {
    label: line(hide(label(this)), 80),
    selector: line(hide(selector), 400),
    html,
    shows,
    density: view.devicePixelRatio,
    frame: view.top === view ? '' : doc.URL,
    host: root.host ? line(hide(label(root.host)), 80) : '',
  };
}"#;

/// A box in the viewport's CSS pixels: left, top, width, height.
type Area = (f64, f64, f64, f64);

/// Around all of a CDP quad.
fn around(quad: &Value) -> Option<Area> {
    let points: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    if points.len() != 8 {
        return None;
    }
    let along = |axis: usize| points.iter().skip(axis).step_by(2).copied();
    let low = |axis| along(axis).fold(f64::INFINITY, f64::min);
    let high = |axis| along(axis).fold(f64::NEG_INFINITY, f64::max);
    Some((low(0), low(1), high(0) - low(0), high(1) - low(1)))
}

/// The part of `area` and a little around it that is in a viewport of this
/// size, if any is.
fn seen((x, y, width, height): Area, view: (f64, f64)) -> Option<Area> {
    let (left, top) = ((x - MARGIN).max(0.0), (y - MARGIN).max(0.0));
    let right = (x + width + MARGIN).min(view.0);
    let bottom = (y + height + MARGIN).min(view.1);
    (right - left >= 1.0 && bottom - top >= 1.0).then_some((left, top, right - left, bottom - top))
}

impl Browsers {
    /// The element at a point of the active tab's viewport. Looking at it is
    /// not driving the page.
    pub(super) async fn pick(&self, key: &str, at: (f64, f64), full: bool) -> Result<Value> {
        if !(at.0.is_finite() && at.1.is_finite() && at.0 >= 0.0 && at.1 >= 0.0) {
            bail!("That point is not on the page.");
        }
        let page = self.page(key)?;
        let url = self
            .world()
            .browsers
            .get(key)
            .and_then(|browser| browser.active())
            .map(|tab| tab.shown_url())
            .unwrap_or_default();
        let picked = page.pick(at, full).await;
        page.cdp.notify(
            &page.session,
            "Runtime.releaseObjectGroup",
            json!({"objectGroup": WORLD}),
        );
        let mut picked = picked?;
        if full {
            picked["url"] = json!(cut(&url, ADDRESS));
        }
        Ok(picked)
    }
}

impl Page {
    async fn pick(&self, at: (f64, f64), full: bool) -> Result<Value> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        let view = |name: &str| {
            metrics["cssLayoutViewport"][name]
                .as_f64()
                .unwrap_or_default()
        };
        let scrolled = (view("pageX"), view("pageY"));
        let nothing = || anyhow!("There is nothing to pick there.");
        // This call counts from the top of the document.
        let hit = self
            .call(
                "DOM.getNodeForLocation",
                json!({"x": (at.0 + scrolled.0) as i64, "y": (at.1 + scrolled.1) as i64}),
            )
            .await
            .map_err(|error| {
                if error.is::<super::cdp::Refused>() {
                    nothing()
                } else {
                    error
                }
            })?;
        let world = self
            .call(
                "Page.createIsolatedWorld",
                json!({"frameId": hit["frameId"], "worldName": WORLD}),
            )
            .await?;
        let found = self
            .call(
                "DOM.resolveNode",
                json!({
                    "backendNodeId": hit["backendNodeId"],
                    "executionContextId": world["executionContextId"],
                    "objectGroup": WORLD,
                }),
            )
            .await?;
        let on = |object: &Value, function: &str, arguments: Value, by_value: bool| {
            json!({
                "objectId": object,
                "functionDeclaration": function,
                "arguments": arguments,
                "returnByValue": by_value,
                "objectGroup": WORLD,
            })
        };
        let element = self
            .call(
                "Runtime.callFunctionOn",
                on(&found["object"]["objectId"], ELEMENT, json!([]), false),
            )
            .await?;
        let object = &element["result"]["objectId"];
        if !object.is_string() {
            return Err(nothing());
        }
        let arguments = json!([{"value": full}, {"value": HTML}, {"value": MARGIN}]);
        let (told, model) = tokio::try_join!(
            self.call("Runtime.callFunctionOn", on(object, TELL, arguments, true)),
            self.call("DOM.getBoxModel", json!({"objectId": object})),
        )?;
        let told = answer(told)?;
        let area = around(&model["model"]["border"]).context("The element has no place there.")?;
        let text = |name: &str, limit: usize| cut(told[name].as_str().unwrap_or_default(), limit);
        let mut picked = json!({
            "label": text("label", LABEL),
            "box": {"x": area.0, "y": area.1, "width": area.2, "height": area.3},
        });
        if !full {
            return Ok(picked);
        }
        picked["selector"] = json!(text("selector", SELECTOR));
        picked["html"] = json!(text("html", HTML_CLOSED));
        for (name, limit) in [("frame", ADDRESS), ("host", LABEL)] {
            let said = match name {
                "frame" => cut(
                    &super::sites::shown(told[name].as_str().unwrap_or_default()),
                    limit,
                ),
                _ => text(name, limit),
            };
            if !said.is_empty() {
                picked[name] = json!(said);
            }
        }
        if told["shows"] == true {
            picked["withheld"] = json!(true);
        } else if let Some((x, y, width, height)) =
            seen(area, (view("clientWidth"), view("clientHeight")))
        {
            let density = told["density"].as_f64().filter(|n| *n > 0.0).unwrap_or(1.0);
            let shot = (x + scrolled.0, y + scrolled.1, width, height);
            // The words do without it.
            if let Ok(taken) = self.capture(shot, false, LONGEST, density).await {
                picked["picture"] = json!({
                    "mimeType": taken.mime, "data": taken.data,
                    "width": taken.width, "height": taken.height,
                });
            }
        }
        Ok(picked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_is_the_part_on_screen_with_a_little_around_it() {
        let view = (400.0, 300.0);
        assert_eq!(
            seen((100.0, 50.0, 80.0, 20.0), view),
            Some((92.0, 42.0, 96.0, 36.0))
        );
        assert_eq!(
            seen((-50.0, 200.0, 1000.0, 5000.0), view),
            Some((0.0, 192.0, 400.0, 108.0))
        );
        assert_eq!(seen((500.0, 10.0, 80.0, 20.0), view), None);
    }

    #[test]
    fn a_turned_element_is_outlined_whole() {
        let quad = json!([10, 0, 20, 10, 10, 20, 0, 10]);
        assert_eq!(around(&quad), Some((0.0, 0.0, 20.0, 20.0)));
        assert_eq!(around(&json!([1, 2])), None);
    }
}
