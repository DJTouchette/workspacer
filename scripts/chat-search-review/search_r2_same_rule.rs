use std::io::*; use serde_json::*; use workspacer_kernel::search_text::*;
fn main(){ let mut out=BufWriter::new(stdout()); for l in stdin().lock().lines(){ let v:Value=from_str(&l.unwrap()).unwrap();
 if let Some(g)=v["gen"].as_str(){ writeln!(out,"{}",workspacer_kernel::user_request::is_generated(g)).unwrap(); continue }
 let (q,t)=(v["q"].as_str().unwrap(),v["t"].as_str().unwrap()); let w=Words::new(q);
 let u=|b:usize| t[..b].encode_utf16().count();
 let p:Vec<Value>=w.places(t).iter().map(|r|json!([u(r.start),u(r.end)])).collect();
 let f=fold(t); writeln!(out,"{}",json!({"w":w.iter().collect::<Vec<_>>(),"enough":w.is_enough(),"all":w.all_in(&f),"raw":w.all_in_text(t),"p":p})).unwrap(); } }
