//! Ties an mpv session to Plex progress reporting.
//!
//! Split by concern, each layer only depending on the ones above it: what a file
//! contains (`tracks`), what to play (`entry`), what mpv settled on (`selection`), what
//! comes next (`playlist`), the pacing of progress reports (`report`), the queue those
//! reports go out on (`writes`), and the live session tying them together (`session`).

mod entry;
mod markers;
mod playlist;
mod report;
mod selection;
mod session;
mod tracks;
mod writes;

#[cfg(test)]
mod fixtures;

pub use entry::{Follow, Kind, Request};
pub use markers::Skip;
pub use session::How;
pub use session::{play, Command, Handle};
pub use tracks::{StreamIds, Subtitle, Tracks};

pub(crate) use entry::Entry;
pub(crate) use markers::{Action, Skipper, Sought};
pub(crate) use report::Reporter;
pub(crate) use selection::{Change, Selection};

use playlist::Playlist;
use writes::{spawn_writes, Write};

/// Whether talking to mpv failed because mpv is no longer there.
fn gone(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>().is_some_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The difference between "you quit mpv" and "something is wrong", which decides
    /// whether the user gets told about it.
    #[test]
    fn a_player_that_has_quit_is_told_apart_from_a_real_failure() {
        let pipe = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
        assert!(gone(&pipe));

        let refused =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(!gone(&refused));

        assert!(!gone(&anyhow::anyhow!("nothing to do with io")));
    }
}
