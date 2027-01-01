//! Lines of {"q":query,"t":text} -> what the Rust rules say, for parity.py; {"u":text} -> who said it, for whose.py.
use std::io::{BufRead, Write};
use serde_json::{json, Value};
use workspacer_kernel::{agent_message::agent_message, hub_blocks::user_words, search_text::{fold, Words}, user_request::is_user_request};
fn main() {
    let mut out = std::io::BufWriter::new(std::io::stdout());
    for line in std::io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let r = if let Some(u) = v["u"].as_str() {
            let w = user_words(u);
            json!({"words": w, "request": is_user_request(w), "agent": agent_message(w).map(|m| m.text)})
        } else {
            let (q, t) = (v["q"].as_str().unwrap(), v["t"].as_str().unwrap());
            let w = Words::new(q);
            let u16s = |b: usize| t[..b].encode_utf16().count();
            json!({"enough": w.is_enough(), "words": w.iter().collect::<Vec<_>>(), "all": w.all_in(&fold(t)),
                "places": w.places(t).into_iter().map(|p| [u16s(p.start), u16s(p.end)]).collect::<Vec<_>>(), "fold": fold(t), "snippet": w.snippet(t)})
        };
        writeln!(out, "{r}").unwrap();
    }
}
