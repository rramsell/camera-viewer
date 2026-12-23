//! A read-only client for the DVR's own recordings, over TCP 9000. The protocol is
//! described in `docs/DVR_PROTOCOL.md`.

pub mod clock;
mod codec;
mod link;
mod playback;
mod session;
mod wire;

#[cfg(test)]
pub mod fake;
#[cfg(test)]
pub mod live;
#[cfg(test)]
pub mod testing;
#[cfg(test)]
pub mod tests;

use std::fmt;
use std::time::Duration;

pub use playback::Playback;
pub use session::{Dvr, Slot};
pub use wire::{Channel, Frame, Recording, MAX_FRAME};

/// Why something could not be read from the DVR. Contains no secrets, so it can be
/// logged and shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DvrError {
    /// The DVR refused the login. No other is tried for a while, so that the
    /// account is not locked.
    LoginRefused(u16),
    /// The username or password is too long for the DVR's login message.
    BadCredentials,
    Unreachable,
    /// The connection closed or went silent.
    Lost,
    /// The DVR answered with an error.
    Refused(u16),
    /// The DVR sent something that could not be understood.
    Garbled(&'static str),
    /// Far more video came than the time asked for can hold.
    TooMuch,
    /// All playbacks are in use.
    Busy,
}

impl DvrError {
    /// A short, fixed name for the API.
    pub fn code(self) -> &'static str {
        match self {
            DvrError::LoginRefused(_) | DvrError::BadCredentials => "login_refused",
            DvrError::Unreachable => "unreachable",
            DvrError::Lost => "lost",
            DvrError::Refused(_) | DvrError::Garbled(_) | DvrError::TooMuch => "failed",
            DvrError::Busy => "busy",
        }
    }

    /// Whether every other request would fail in the same way just now.
    pub fn affects_all(self) -> bool {
        matches!(
            self,
            DvrError::LoginRefused(_) | DvrError::BadCredentials | DvrError::Unreachable
        )
    }
}

impl fmt::Display for DvrError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            DvrError::LoginRefused(code) => {
                let why = match code {
                    3 | 10 => "already logged in",
                    11 => "no such user",
                    12 | 18 => "wrong password",
                    13 => "this address is filtered",
                    14 => "the user is disabled",
                    15 => "the password must be changed",
                    50 => "no permission",
                    66 => "too many users",
                    _ => "unknown reason",
                };
                write!(f, "the DVR refused the login: {why} (code {code})")
            }
            DvrError::BadCredentials => f.write_str("the DVR username or password is too long"),
            DvrError::Unreachable => f.write_str("the DVR could not be reached"),
            DvrError::Lost => f.write_str("the DVR stopped responding"),
            DvrError::Refused(code) => write!(f, "the DVR refused the request (code {code})"),
            DvrError::Garbled(what) => f.write_str(what),
            DvrError::TooMuch => f.write_str("the DVR sent more video than there can be"),
            DvrError::Busy => f.write_str("too many recordings are being played"),
        }
    }
}

/// How long to wait for things. Tests use shorter times.
#[derive(Clone, Copy)]
pub struct Timing {
    /// Longest wait to connect, or for the reply to a login or playback request.
    pub reply: Duration,
    /// Longest wait for a search, which can be slow on a busy DVR.
    pub search: Duration,
    pub keepalive: Duration,
    /// The main connection is dropped if nothing arrives for this long.
    pub silence: Duration,
    /// The main connection is closed after this long unused.
    pub idle: Duration,
    /// Shortest time between logins.
    pub login_spacing: Duration,
    /// Wait after a refused login, and after one refused for too many users.
    pub refused: Duration,
    pub too_many_users: Duration,
    /// Playback data is requested again if none arrives for this long.
    pub ask_again: Duration,
    /// Longest wait for one frame, however many tries it takes and however much else
    /// arrives, and for the first keyframe. It normally takes a second at most.
    pub frame: Duration,
    /// How long a new viewer waits for another's playback to end.
    pub slot: Duration,
    /// A paused viewer's DVR connection is let go after this long.
    pub release: Duration,
    /// After this much longer the playback is closed.
    pub paused: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            reply: Duration::from_secs(5),
            search: Duration::from_secs(10),
            keepalive: Duration::from_secs(3),
            silence: Duration::from_secs(15),
            idle: Duration::from_secs(5 * 60),
            login_spacing: Duration::from_secs(5),
            refused: Duration::from_secs(15 * 60),
            too_many_users: Duration::from_secs(60),
            ask_again: Duration::from_secs(2),
            frame: Duration::from_secs(30),
            slot: Duration::from_secs(3),
            release: Duration::from_secs(60),
            paused: Duration::from_secs(10 * 60),
        }
    }
}
