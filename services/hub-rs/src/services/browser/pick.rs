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

/// What [`REMEMBER`] tells the hub with.
pub(super) const TYPED: &str = "workspacerTyped";

/// Runs in every document, in our world: notes each password field that is
/// typed in, which stays one when the page shows it in letters, and tells the
/// hub what it holds, for the page may repeat that in another frame, in its
/// next document or in its address. Something typed into a component whose
/// tree is closed to us is noted with the component.
const REMEMBER: &str = r"(() => {
  const written = globalThis.written = new WeakMap();
  const shut = globalThis.shut = new WeakSet();
  const masked = (e) => e.type === 'password' || (getComputedStyle(e).webkitTextSecurity || 'none') !== 'none';
  const hear = (event) => {
    const e = event.composedPath()[0];
    if (!e || e.nodeType !== 1) return;
    if (e.localName !== 'input' && e.localName !== 'textarea') {
      if (event.isTrusted && e.localName !== 'select' && !e.shadowRoot && !e.isContentEditable) shut.add(e);
      return;
    }
    if (!written.has(e)) {
      if (!masked(e)) return;
      written.set(e, crypto.getRandomValues(new Uint32Array(2)).join('-'));
    }
    if (e.value && e.value.length <= 1000) globalThis.workspacerTyped?.(JSON.stringify([written.get(e), e.value]));
  };
  addEventListener('beforeinput', hear, true);
  addEventListener('input', hear, true);
})()";

/// Prepares a tab's documents for [`REMEMBER`], then puts it in them.
pub(super) fn listen() -> Value {
    json!({"name": TYPED, "executionContextName": WORLD})
}
pub(super) fn remember() -> Value {
    json!({"source": REMEMBER, "worldName": WORLD, "runImmediately": true})
}

/// What was typed in the password fields of one Browser, by field. Only in
/// memory, and only to leave it out of what is told of a page.
#[derive(Default)]
pub(super) struct Typed(std::collections::VecDeque<(String, String)>);

impl Typed {
    const FIELDS: usize = 64;

    /// A [`TYPED`] message.
    pub(super) fn hear(&mut self, payload: &str) {
        let Ok((field, value)) = serde_json::from_str::<(String, String)>(payload) else {
            return;
        };
        self.0.retain(|(of, _)| *of != field);
        self.0.push_back((field, value));
        if self.0.len() > Self::FIELDS {
            self.0.pop_front();
        }
    }

    fn values(&self) -> Vec<String> {
        self.0.iter().map(|(_, value)| value.clone()).collect()
    }
}

/// An address without the values in it that are nobody's business: what a
/// form put there, a token, or something `typed`.
fn address(url: &str, typed: &[String]) -> String {
    const HIDDEN: &str = "hidden";
    // Fields people name in their addresses; "key" and "code" are too common
    // to find within a word.
    let private = |name: &str| {
        let name = name.to_lowercase();
        let within = ["pass", "pwd", "secret", "token", "otp", "cvc", "cvv"];
        within.iter().any(|part| name.contains(part))
            || [
                "key",
                "code",
                "pin",
                "sig",
                "signature",
                "session",
                "sid",
                "auth",
                "oauth",
                "authorization",
            ]
            .iter()
            .any(|word| name.split(['_', '-', '.']).any(|part| part == *word))
            || name.replace(['-', '_'], "").ends_with("apikey")
    };
    let holds = |text: &str| {
        typed
            .iter()
            .any(|word| text == word || word.chars().count() >= 4 && text.contains(word.as_str()))
    };
    let pairs = |text: &str| {
        let mut any = false;
        let kept = url::form_urlencoded::parse(text.as_bytes()).map(|(name, value)| {
            let hide = !value.is_empty() && private(&name) || holds(&value);
            any |= hide || holds(&name);
            let name = if holds(&name) { HIDDEN.into() } else { name };
            (name, if hide { HIDDEN.into() } else { value })
        });
        let text = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(kept)
            .finish();
        any.then_some(text)
    };
    let Ok(mut parsed) = url::Url::parse(url) else {
        return if holds(url) {
            HIDDEN.into()
        } else {
            url.into()
        };
    };
    if let Some(query) = parsed.query().and_then(pairs) {
        parsed.set_query(Some(&query));
    }
    // A fragment may be a route with a query of its own.
    if let Some(fragment) = parsed.fragment().map(str::to_owned) {
        let (route, query) = match fragment.split_once('?') {
            Some((route, query)) => (format!("{route}?"), query),
            None => (String::new(), fragment.as_str()),
        };
        if let Some(query) = query.contains('=').then(|| pairs(query)).flatten() {
            parsed.set_fragment(Some(&format!("{route}{query}")));
        }
    }
    // Anywhere else, whichever way it is written.
    let whole = ["+", "&", "="]
        .iter()
        .zip(["%2B", "%26", "%3D"])
        .fold(parsed.to_string(), |text, (sign, code)| {
            text.replace(sign, code)
        });
    let mut decoded = url::form_urlencoded::parse(whole.as_bytes());
    if decoded.any(|(text, _)| holds(&text)) {
        let origin = parsed.origin();
        return match origin.is_tuple() {
            true => format!("{}/{HIDDEN}", origin.ascii_serialization()),
            false => HIDDEN.into(),
        };
    }
    parsed.to_string()
}

/// The page's own names for its fields and pictures stand in front of what a
/// form and a document have themselves (`<input name=id>`), in our world too:
/// so everything is asked by way of the prototypes.
const DOM: &str = r"
  const own = (P, name) => {
    const { get, value } = Object.getOwnPropertyDescriptor(P.prototype, name);
    return get ? (e) => get.call(e) : (e, ...rest) => value.apply(e, rest);
  };
  const type = own(Node, 'nodeType'), up = own(Node, 'parentElement'), rootOf = own(Node, 'getRootNode'), docOf = own(Node, 'ownerDocument'), inside = own(Node, 'childNodes');
  const nameOf = own(Element, 'localName'), attr = own(Element, 'getAttribute'), attrs = own(Element, 'attributes'), classes = own(Element, 'classList');
  const tree = own(Element, 'shadowRoot'), box = own(Element, 'getBoundingClientRect'), matches = own(Element, 'matches');
  const before = own(Element, 'previousElementSibling'), after = own(Element, 'nextElementSibling');
  const viewOf = own(Document, 'defaultView');
  const all = (root, selector) => (type(root) === 9 ? Document : type(root) === 11 ? DocumentFragment : Element).prototype.querySelectorAll.call(root, selector);
";

/// The element a pick at `this` is about: not a text, nor a line of an icon.
const ELEMENT: &str = r"
  let e = type(this) === 9 ? own(Document, 'documentElement')(this) : type(this) === 1 ? this : up(this) || rootOf(this).host;
  while (e && e instanceof SVGElement && e.ownerSVGElement) e = e.ownerSVGElement;
  return e;
";

/// What is told of `this`; with `full` false only what it is called.
const TELL: &str = r#"
  const [full, htmlLimit, margin, heard] = given;
  const line = (text, limit) => {
    const flat = String(text ?? '').replace(/[\s\p{C}]+/gu, ' ').trim();
    // Half of a character cut in two is no text.
    return (flat.length > limit ? flat.slice(0, limit) + '…' : flat).replace(/\p{Cs}/gu, '');
  };
  const label = (e) => nameOf(e) + (attr(e, 'id') ? '#' + attr(e, 'id') : [...classes(e)].slice(0, 2).map((c) => '.' + c).join(''));

  // Every document we may read, from the outermost: `frames` are the frame
  // elements down to it.
  const doc = docOf(this), view = viewOf(doc), root = rootOf(this);
  let outer = view;
  try { while (outer.parent !== outer && outer.parent.document) outer = outer.parent; } catch (_) {}
  const roots = [], unread = [];
  const look = (root, frames) => {
    roots.push({ root, frames });
    for (const e of all(root, '*')) {
      const shade = tree(e) || (e === own_host ? own_tree : null);
      if (shade) look(shade, frames);
      if (globalThis.shut?.has(e)) unread.push({ e, frames });
      const name = nameOf(e);
      if (name === 'iframe' || name === 'frame' || name === 'object' || name === 'embed') {
        let inner = null;
        try { inner = e.contentDocument; } catch (_) {}
        if (inner) look(inner, [...frames, e]);
        else if (!/^image\//i.test(e.type || '') && e.checkVisibility({ visibilityProperty: true, opacityProperty: true })) unread.push({ e, frames });
      }
    }
  };
  // A closed tree is open to who picks inside it.
  const own_tree = root.mode === 'closed' ? root : null, own_host = own_tree && root.host;

  // Fields whose contents are nobody's business, whatever type they have at
  // the moment: a password that is shown is still one.
  const PRIVATE = /pass-?\s?(word|wd|phrase|code)|pwd|one-?\s?time|\botp\b|secret|token|api-?\s?key|\bpin\b|cvc|cvv|cc-(number|csc)|card-?\s?number/i;
  const known = new Set(heard);
  const dotted = (e) => (viewOf(docOf(e))?.getComputedStyle(e).webkitTextSecurity || 'none') !== 'none';
  const isField = (e) => nameOf(e) === 'input' || nameOf(e) === 'textarea';
  const isPrivate = (e) => isField(e) &&
    (e.type === 'password' || globalThis.written?.has(e) || known.has(e.value) || dotted(e) || rootOf(e).mode === 'closed' ||
      PRIVATE.test([attr(e, 'autocomplete'), attr(e, 'name'), attr(e, 'id'), attr(e, 'placeholder'), attr(e, 'aria-label'),
        ...[...(e.labels || [])].map((l) => l.textContent.slice(0, 200))].join(' ')));
  // What a checkbox or a button stands for is not typed.
  const typeable = (e) => !['checkbox', 'radio', 'button', 'submit', 'reset', 'image', 'file', 'range', 'color'].includes(e.type);
  const fields = [];
  if (full) {
    look(outer.document, []);
    for (const { root, frames } of roots)
      for (const e of all(root, 'input, textarea')) if (typeable(e) && e.value && isPrivate(e)) fields.push({ e, frames });
  }
  const typed = [...new Set([...known, ...fields.map(({ e }) => e.value)])].sort((a, b) => b.length - a.length);
  const spelled = new Set();
  for (const word of typed) if (word.length >= 4) {
    spelled.add(word);
    try { const coded = encodeURIComponent(word); spelled.add(coded).add(coded.replace(/%20/g, '+')); } catch (_) {}
  }
  // A page may repeat what was typed. A short one is only known for sure
  // where it stands alone.
  const hide = (text) => {
    text = String(text ?? '');
    if (typed.includes(text) || typed.includes(text.trim())) return '[hidden]';
    for (const word of spelled) text = text.split(word).join('[hidden]');
    return text;
  };
  if (!full) return { label: line(hide(label(this)), 80) };

  // The tag's name and what else it goes by, and its place among those alike.
  const step = (e) => {
    let name = '';
    for (const by of ['data-testid', 'data-test', 'data-cy']) {
      const value = attr(e, by);
      if (value && value.length <= 60) { name = `[${by}="${CSS.escape(value)}"]`; break; }
    }
    const id = attr(e, 'id');
    if (!name && id && id.length <= 60) name = '#' + CSS.escape(id);
    const named = name !== '';
    name ||= CSS.escape(nameOf(e)) + [...classes(e)].filter((c) => c.length <= 40).slice(0, 2).map((c) => '.' + CSS.escape(c)).join('');
    let place = 1, alike = false;
    const same = (o) => { if (named ? matches(o, name) : nameOf(o) === nameOf(e)) alike = true; };
    for (let o = before(e); o; o = before(o)) { if (nameOf(o) === nameOf(e)) place++; same(o); }
    for (let o = after(e); o && !alike; o = after(o)) same(o);
    return name + (alike ? `:nth-of-type(${place})` : '');
  };
  let selector = '';
  for (let e = this; e && selector.length < 400; e = up(e)) {
    selector = step(e) + (selector ? ' > ' + selector : '');
    try { if (all(root, selector).length === 1) break; } catch (_) { break; }
  }

  const escaped = (text) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  const LEFT_OUT = ['script', 'style', 'noscript', 'template', 'link', 'meta'];
  const EMPTY = ['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'source', 'track', 'wbr'];
  let html = '', full_up = false;
  const room = () => { if (html.length >= htmlLimit && !full_up) { full_up = true; html += '…'; } return !full_up; };
  const write = (node, depth) => {
    if (!room()) return;
    if (type(node) === 3) {
      const text = line(hide(node.data), 300);
      if (text) html += escaped(text);
      return;
    }
    if (type(node) !== 1 || LEFT_OUT.includes(nameOf(node))) return;
    const tag = line(nameOf(node), 40);
    html += '<' + tag;
    const shut = isPrivate(node);
    for (const { name, value } of [...attrs(node)].slice(0, 20)) {
      if (/^(on|nonce$|srcdoc$)/.test(name)) continue;
      if (name === 'value' && (shut || (nameOf(node) === 'input' && node.type === 'hidden'))) continue;
      const said = /^\s*data:/i.test(value) ? 'data:…' : line(hide(value), 120);
      html += ` ${line(hide(name), 40)}` + (said ? `="${escaped(said)}"` : '');
      if (!room()) break;
    }
    html += '>';
    if (EMPTY.includes(nameOf(node))) return;
    const within = inside(tree(node) || (node === own_host ? own_tree : null) || node);
    if (nameOf(node) === 'svg' || depth >= 8) html += within.length ? '…' : '';
    else if (!shut) {
      for (const child of within) {
        if (full_up) break;
        write(child, depth + 1);
      }
    }
    html += `</${tag}>`;
  };
  write(this, 0);

  // Whether a picture of it could show one of those in letters: in a field,
  // in the page's words, or where we cannot look. Two things in different
  // frames are compared where the frames that hold them part.
  const mine = (() => {
    const found = roots.find(({ root: at }) => at === root);
    return [...(found ? found.frames : []), this];
  })();
  const near = (a, b, around) => b.width > 3 && b.height > 3 && b.right > a.left - around && b.left < a.right + around &&
    b.bottom > a.top - around && b.top < a.bottom + around;
  const over = (e, frames, rect) => {
    const its = [...frames, e];
    let at = 0;
    while (at < its.length - 1 && at < mine.length - 1 && its[at] === mine[at]) at++;
    // A frame may be drawn smaller or larger than it is inside.
    return near(box(mine[at]), at === its.length - 1 && rect ? rect : box(its[at]), at === mine.length - 1 && mine.length === 1 ? margin : margin * 4);
  };
  const letters = (e) => e.type !== 'password' && !dotted(e);
  const says = (text) => { for (const word of spelled) if (text.includes(word)) return true; return false; };
  let shows = fields.some(({ e, frames }) => letters(e) && over(e, frames)) ||
    unread.some(({ e, frames }) => over(e, frames)) || (spelled.size > 0 && says(typeof this.innerText === 'string' ? this.innerText : ''));
  if (!shows && typed.length) shows = roots.some(({ root, frames }) => {
    const texts = Document.prototype.createTreeWalker.call(document, root, NodeFilter.SHOW_TEXT);
    while (texts.nextNode()) {
      const node = texts.currentNode;
      if (!says(node.data) && !typed.includes(node.data.trim())) continue;
      const range = docOf(node).createRange();
      range.selectNodeContents(node);
      if (over(up(node) || rootOf(node).host || node, frames, range.getBoundingClientRect())) return true;
    }
    for (const e of all(root, 'input, textarea, select')) if (says(e.value || '') && letters(e) && over(e, frames)) return true;
    return false;
  });

  return {
    label: line(hide(label(this)), 80),
    selector: line(hide(selector), 400),
    html,
    shows,
    density: view.devicePixelRatio,
    frame: view.top === view ? '' : own(Document, 'URL')(doc),
    host: root.host ? line(hide(label(root.host)), 80) : '',
  };
"#;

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
        let typed = || {
            let world = self.world();
            let browser = world.browsers.get(key);
            browser.map(|b| b.typed.values()).unwrap_or_default()
        };
        let picked = page.pick(at, full, typed).await;
        page.cdp.notify(
            &page.session,
            "Runtime.releaseObjectGroup",
            json!({"objectGroup": WORLD}),
        );
        let mut picked = picked?;
        if full {
            let url = self
                .world()
                .browsers
                .get(key)
                .and_then(|browser| browser.active())
                .map(|tab| tab.shown_url())
                .unwrap_or_default();
            // The address of the user's own list of boards is their key to it.
            let mut hidden = typed();
            if let Some(boards) = self.boards.get() {
                hidden.extend(boards.key_in(&url));
                if let Some((id, title)) = boards.board_at(&url) {
                    picked["board"] = json!({"id": id, "title": title});
                }
            }
            picked["url"] = json!(cut(&address(&url, &hidden), ADDRESS));
        }
        Ok(picked)
    }
}

impl Page {
    async fn pick(
        &self,
        at: (f64, f64),
        full: bool,
        typed: impl Fn() -> Vec<String>,
    ) -> Result<Value> {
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
        let on = |object: &Value, body: &str, given: Value, by_value: bool| {
            json!({
                "objectId": object,
                "functionDeclaration": format!("function (given) {{{DOM}{body}}}"),
                "arguments": [{"value": given}],
                "returnByValue": by_value,
                "objectGroup": WORLD,
            })
        };
        let element = self
            .call(
                "Runtime.callFunctionOn",
                on(&found["object"]["objectId"], ELEMENT, Value::Null, false),
            )
            .await?;
        let object = &element["result"]["objectId"];
        if !object.is_string() {
            return Err(nothing());
        }
        let typed = if full { typed() } else { Vec::new() };
        let given = json!([full, HTML, MARGIN, typed]);
        let (told, model) = tokio::try_join!(
            self.call("Runtime.callFunctionOn", on(object, TELL, given, true)),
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
                    &address(
                        &super::sites::shown(told[name].as_str().unwrap_or_default()),
                        &typed,
                    ),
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
    fn an_address_keeps_what_was_typed_to_itself() {
        let typed = ["hunter 2".to_owned(), "abc".into()];
        for (url, told) in [
            ("http://a.b/get?q=red&page=2", "http://a.b/get?q=red&page=2"),
            (
                "http://a.b/get?user=ann&pw=hunter+2",
                "http://a.b/get?user=ann&pw=hidden",
            ),
            (
                "http://a.b/get?q=abcd&r=abc",
                "http://a.b/get?q=abcd&r=hidden",
            ),
            (
                "http://a.b/?password=x1#top",
                "http://a.b/?password=hidden#top",
            ),
            (
                "http://a.b/#access_token=x1",
                "http://a.b/#access_token=hidden",
            ),
            ("http://a.b/#/in?code=x1", "http://a.b/#/in?code=hidden"),
            ("http://a.b/keys?monkey=1", "http://a.b/keys?monkey=1"),
            ("http://a.b/hunter%202/x", "http://a.b/hidden"),
            ("data:text/html,hunter 2", "hidden"),
            (
                "http://a.b/?author=ann&auth=x",
                "http://a.b/?author=ann&auth=hidden",
            ),
            ("about:srcdoc", "about:srcdoc"),
        ] {
            assert_eq!(address(url, &typed), told);
        }
    }

    #[test]
    fn a_field_is_heard_once_and_the_oldest_go() {
        let mut typed = Typed::default();
        for payload in [r#"["1","h"]"#, r#"["1","hun"]"#, r#"["2","x"]"#, "{}"] {
            typed.hear(payload);
        }
        assert_eq!(typed.values(), ["hun", "x"]);
        (0..70).for_each(|n| typed.hear(&format!(r#"["f{n}","v"]"#)));
        assert_eq!(typed.values().len(), Typed::FIELDS);
        assert!(!typed.values().contains(&"hun".to_owned()));
    }

    #[test]
    fn a_turned_element_is_outlined_whole() {
        let quad = json!([10, 0, 20, 10, 10, 20, 0, 10]);
        assert_eq!(around(&quad), Some((0.0, 0.0, 20.0, 20.0)));
        assert_eq!(around(&json!([1, 2])), None);
    }
}
