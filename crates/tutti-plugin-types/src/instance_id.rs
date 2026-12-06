//! [`InstanceId`]: which loaded plugin an object reaches.

use tutti_rt::Mint;

/// Which plugin instance a handle reaches: one created plugin, numbered
/// once and unique within the process for its lifetime. A handle and its
/// clones share it; a crash recovery, a reload or a replace loads the
/// plugin again and gets a new instance, so ids from before differ from
/// ids after.
///
/// It keeps nothing of the plugin alive, so any thread may hold and copy it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, tutti_rt::Id)]
pub struct InstanceId(std::num::NonZeroU64);

impl InstanceId {
    /// The id of a plugin instance being created: no other call returns it again.
    #[must_use]
    pub fn next() -> Self {
        static INSTANCES: Mint = Mint::new();
        Self::mint(&INSTANCES)
    }
}

#[cfg(test)]
mod tests {
    use super::InstanceId;
    use std::collections::HashSet;

    const THREADS: usize = 8;
    const PER_THREAD: usize = 500;

    /// Spec: tutti.fund.identity#2
    #[test]
    fn ids_minted_from_many_threads_are_pairwise_distinct() {
        let ids: Vec<InstanceId> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        (0..PER_THREAD)
                            .map(|_| InstanceId::next())
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().expect("minting thread"))
                .collect()
        });
        let distinct: HashSet<InstanceId> = ids.iter().copied().collect();
        assert_eq!(distinct.len(), THREADS * PER_THREAD);
        assert!(ids.iter().all(|id| id.get() != 0));
    }
}
