//! A chat's memory goes back to the system once its log is forgotten. A test
//! binary runs on the system allocator, as the native app and the hub do.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use claudemon::session::conversation::{ConversationItem, ConversationStore};

fn resident_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u64>()
        .unwrap()
        / 1024
}

#[test]
fn a_forgotten_chats_memory_goes_back_to_the_system() {
    claudemon::memory::keep_trimmed();
    let store = Arc::new(ConversationStore::new());
    // Every other item stays, so the freed ones are holes the allocator never
    // gives back by itself.
    std::thread::scope(|threads| {
        for n in 0..4 {
            let store = store.clone();
            threads.spawn(move || {
                for i in 0..4000 {
                    let text = "x".repeat(8 * 1024);
                    let item = || ConversationItem::AssistantText {
                        text: text.clone(),
                        timestamp: None,
                    };
                    store.push(&format!("ends-{n}"), vec![item()]);
                    if i % 8 == 0 {
                        store.push(&format!("stays-{n}"), vec![item()]);
                    }
                }
            });
        }
    });
    let held = resident_mb();
    for n in 0..4 {
        store.forget(&format!("ends-{n}"));
    }
    let freed = resident_mb();
    let deadline = Instant::now() + Duration::from_secs(30);
    while resident_mb() > held / 2 {
        assert!(
            Instant::now() < deadline,
            "still resident: {} MB of {held} ({freed} right after)",
            resident_mb()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}
