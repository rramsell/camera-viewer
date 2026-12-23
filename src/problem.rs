//! Everything that can keep a save from finishing, under one fixed name each. The
//! uploader sends these to the viewer, and the viewer keeps and shows them, so that no
//! text from the DVR or from Proton's tool ever reaches a page.

use serde::{Deserialize, Serialize};

use crate::dvr::DvrError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    LoginRefused,
    DvrUnreachable,
    DvrLost,
    DvrFailed,
    DvrBusy,
    /// The DVR may still be writing the recording.
    Growing,
    /// Less video came than was asked for.
    Short,
    /// Far more video came than the recording can hold.
    TooMuch,
    /// The DVR no longer lists the recording.
    Gone,
    /// The uploader could not be reached, or went away.
    Uploader,
    /// The uploader is busy with something else.
    Busy,
    /// The video could not be made into a file.
    Processing,
    SignedOut,
    Full,
    RateLimited,
    Network,
    Timeout,
    /// Proton does not list the file, or lists it with another size.
    Mismatch,
    #[serde(other)]
    Unknown,
}

/// What to do about a problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    /// Try again later, and later still each time.
    Retry,
    /// Look again shortly. Nothing is wrong.
    Wait,
    /// No other save would do better, so hold them all back.
    Pause,
    GiveUp,
}

impl Problem {
    pub fn response(self) -> Response {
        match self {
            Problem::Growing => Response::Wait,
            Problem::SignedOut | Problem::Full => Response::Pause,
            Problem::Gone | Problem::TooMuch => Response::GiveUp,
            _ => Response::Retry,
        }
    }
}

impl From<DvrError> for Problem {
    fn from(e: DvrError) -> Self {
        match e {
            DvrError::LoginRefused(_) | DvrError::BadCredentials => Problem::LoginRefused,
            DvrError::Unreachable => Problem::DvrUnreachable,
            DvrError::Lost => Problem::DvrLost,
            DvrError::Refused(_) | DvrError::Garbled(_) => Problem::DvrFailed,
            DvrError::TooMuch => Problem::TooMuch,
            DvrError::Busy => Problem::DvrBusy,
        }
    }
}

/// Whether the uploader can use the Proton account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proton {
    Connected,
    SignedOut,
    /// Signed in as far as is known, but Proton could not be asked.
    Trouble,
    /// The uploader does not answer.
    Unreachable,
    /// There is no token for the uploader.
    NotSetUp,
    /// Not known yet.
    #[serde(other)]
    Checking,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_a_newer_uploader_are_retried() {
        let p: Problem = serde_json::from_str(r#""something_new""#).unwrap();
        assert_eq!((p, p.response()), (Problem::Unknown, Response::Retry));
        assert_eq!(
            serde_json::to_string(&Problem::SignedOut).unwrap(),
            r#""signed_out""#
        );
    }
}
