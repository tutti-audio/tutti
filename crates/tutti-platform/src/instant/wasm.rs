//! The web: `performance.now()`, where std's `Instant::now` panics.

pub(super) use web_time::Instant as Inner;
