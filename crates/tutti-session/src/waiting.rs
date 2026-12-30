//! Why a wait for a result gave none.

use std::error;
use std::fmt;

/// Why a `try_wait` gave no result, such as [`Task::try_wait`](crate::Task::try_wait).
#[derive(Debug)]
pub enum TryWaitError<E> {
    /// There is no result yet.
    Pending,
    /// The work failed, with this error.
    Failed(E),
    /// The result was given before.
    Taken,
}

/// Why a `wait_timeout` or a `wait_deadline` gave no result, such as
/// [`Task::wait_timeout`](crate::Task::wait_timeout).
#[derive(Debug)]
pub enum WaitTimeoutError<E> {
    /// There was no result in time. The work goes on, and can be waited for again.
    Timeout,
    /// The work failed, with this error.
    Failed(E),
    /// The result was given before.
    Taken,
}

const TAKEN_MESSAGE: &str = "the result was given before";

impl<E: fmt::Display> fmt::Display for TryWaitError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("there is no result yet"),
            Self::Failed(error) => error.fmt(f),
            Self::Taken => f.write_str(TAKEN_MESSAGE),
        }
    }
}

impl<E: fmt::Display> fmt::Display for WaitTimeoutError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("there was no result in time"),
            Self::Failed(error) => error.fmt(f),
            Self::Taken => f.write_str(TAKEN_MESSAGE),
        }
    }
}

impl<E: error::Error> error::Error for TryWaitError<E> {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Failed(error) => error.source(),
            Self::Pending | Self::Taken => None,
        }
    }
}

impl<E: error::Error> error::Error for WaitTimeoutError<E> {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Failed(error) => error.source(),
            Self::Timeout | Self::Taken => None,
        }
    }
}
