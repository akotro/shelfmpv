mod chapters;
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

pub use entry::{Kind, Request};
pub use markers::Skip;
pub use session::How;
pub use session::{play, Command, Handle, Pick};
pub use tracks::{StreamIds, Subtitle, Tracks};

pub(crate) use entry::Entry;
pub(crate) use markers::{Action, Segment, Skipper, Sought};
pub(crate) use report::Reporter;
pub(crate) use selection::Selection;

use playlist::Playlist;
use writes::{spawn_writes, Write};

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
