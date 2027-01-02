//! Which hosted repository a git remote or a pull request URL names: the
//! kernel's, as the engine finds pull requests in messages by the same rules.
pub(crate) use workspacer_kernel::remote::{
    Kind, PrRef, Repo, encode, parse_pull_request, parse_remote,
};
