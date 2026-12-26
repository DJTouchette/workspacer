//! Wire DTO parsing: the payload shapes of the Hub's published language,
//! read into the contexts' typed read models. One file per context; each
//! exposes plain entry points (`session_id`, `merge_session_row`, ...) so the
//! read models never have to know a field alias.
pub mod browser;
pub mod conversation;
pub mod decode;
pub mod fleet;
pub mod launch;
pub mod lookout;
pub mod session;
pub mod session_sets;
pub mod shell;
pub mod topology;
pub mod usage;
pub mod workspace;

pub use session::{merge_session_row, session_id};
