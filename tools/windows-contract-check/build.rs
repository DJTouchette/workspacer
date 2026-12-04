//! This crate mounts claudemon's `wrapper/pty.rs` without the rest of the
//! engine: `pty_standalone` leaves out its agent-shim backend.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(pty_standalone)");
    println!("cargo::rustc-cfg=pty_standalone");
}
