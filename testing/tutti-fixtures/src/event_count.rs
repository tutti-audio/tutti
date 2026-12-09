//! A tracing subscriber that counts events, for a test that pins what a path logs.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tracing::Level;

/// Counts the events a thread logs while it is the thread's subscriber
/// (`tracing::subscriber::with_default`). A clone shares the count, so the test keeps
/// one to read after handing the other to `with_default`.
#[derive(Clone, Debug, Default)]
pub struct EventCount {
    seen: Arc<AtomicUsize>,
    only: Option<Level>,
}

impl EventCount {
    /// A count of every event.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts only the events of exactly `level`.
    #[must_use]
    pub fn only(mut self, level: Level) -> Self {
        self.only = Some(level);
        self
    }

    /// The events counted so far, by this handle and every clone of it.
    #[must_use]
    pub fn count(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

impl tracing::Subscriber for EventCount {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if self
            .only
            .is_none_or(|level| level == *event.metadata().level())
        {
            self.seen.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_a_warning_and_a_note() {
        tracing::warn!("a warning");
        tracing::info!("a note");
    }

    #[test]
    fn only_counts_events_of_its_level_and_new_counts_every_event() {
        let warns = EventCount::new().only(Level::WARN);
        tracing::subscriber::with_default(warns.clone(), log_a_warning_and_a_note);
        assert_eq!(warns.count(), 1, "the warn counts and the info does not");
        let every = EventCount::new();
        tracing::subscriber::with_default(every.clone(), log_a_warning_and_a_note);
        assert_eq!(every.count(), 2);
    }
}
