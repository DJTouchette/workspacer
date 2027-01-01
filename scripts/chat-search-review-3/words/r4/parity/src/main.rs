//! Lines of {"q":query,"t":text}: what the Rust rules say; {"u":text}: who said it, as the engine's `said` has it;
//! {"fleet":kind,"entries":[..],"ordinary":bool}: the hub's real message of it and who said that; {"link":{..}}: likewise.
use std::io::{BufRead, Write};
use serde_json::{json, Value};
use workspacer_kernel::{agent_message::agent_message, hub_blocks::strip_hub_blocks, search_text::{fold, Words}, user_request::{is_generated, is_user_request}};
#[allow(dead_code, unused_imports)]
mod services {
    pub mod fleet {
        pub mod progress {
            pub fn js_space(c: char) -> bool { matches!(c,'\u{0009}'..='\u{000d}'|'\u{0020}'|'\u{00a0}'|'\u{1680}'|'\u{2000}'..='\u{200a}'|'\u{2028}'|'\u{2029}'|'\u{202f}'|'\u{205f}'|'\u{3000}'|'\u{feff}') }
            pub fn flatten_note(note: &str) -> String { note.split(js_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ") }
        }
        pub mod child_finishes { pub fn is_ending(text: &str) -> bool { text.starts_with("its process") } }
        #[path = "/tmp/claude-0/s/685939380405/scratchpad/w/r4/services/hub-rs/src/services/fleet/fleet_messages.rs"] pub mod fleet_messages;
    }
    #[path = "/tmp/claude-0/s/685939380405/scratchpad/w/r4/services/hub-rs/src/services/sessions/link_updates.rs"] pub mod link_updates;
}
use services::{fleet::fleet_messages, link_updates as l};
fn who(u: &str) -> Value {
    let w = strip_hub_blocks(u).unwrap_or(u);
    let (who, said) = match agent_message(w) { Some(m) => ("agent", m.text), None if is_generated(w) && !w.starts_with("<bash-input") => ("nobody", ""), None if w.trim().is_empty() => ("nobody", ""), None => ("USER", w) };
    json!({"who": who, "said": said, "request": is_user_request(w)})
}
fn main() {
    let mut out = std::io::BufWriter::new(std::io::stdout());
    for line in std::io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let s = |v: &Value| v.as_str().unwrap().to_owned();
        let r = if let Some(u) = v["u"].as_str() { who(u) }
        else if v["fleet"].is_string() {
            let t = fleet_messages::build(&s(&v["fleet"]), v["entries"].as_array().unwrap(), v["ordinary"] == true).unwrap();
            let mut r = who(&t); r["text"] = json!(t); r
        } else if v["link"].is_object() {
            let k = &v["link"]; let src = s(&k["source"]);
            let mut t = l::header(&src, &s(&k["header"]), "o/r #3", "https://x", 1);
            for c in k["comments"].as_array().unwrap() { t += &l::entry("a.rs:1", "T"); t += &l::comment("rev", c.as_str().unwrap()); }
            let parts: Vec<String> = k["tails"].as_array().unwrap().iter().map(s).collect();
            t += &l::tail(&src, &parts.iter().map(String::as_str).collect::<Vec<_>>());
            let mut r = who(&t); r["text"] = json!(t); r
        } else {
            let (q, t) = (v["q"].as_str().unwrap(), v["t"].as_str().unwrap()); let w = Words::new(q);
            let u16s = |b: usize| t[..b].encode_utf16().count();
            json!({"enough": w.is_enough(), "words": w.iter().collect::<Vec<_>>(), "all": w.all_in(&fold(t)), "intext": w.all_in_text(t),
                "places": w.places(t).into_iter().map(|p| [u16s(p.start), u16s(p.end)]).collect::<Vec<_>>(), "fold": fold(t), "snippet": w.snippet(t)})
        };
        writeln!(out, "{r}").unwrap();
    }
}
