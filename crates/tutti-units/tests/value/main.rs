//! The value types' range contracts.

/// An allocation inside an `RtScope` aborts the running test.
#[global_allocator]
static ALLOC: tutti_fixtures::RtAllocCheck = tutti_fixtures::RtAllocCheck;

mod beats_per_cycle_range;
mod bits_range;
mod bpm_range;
mod count_in_beats_range;
mod count_in_seconds_range;
mod distance_range;
mod frames_per_beat_range;
mod modulation_range;
mod normalized_range;
mod param_range;
mod playback_rate_range;
mod ranged_derive;
mod sample_rate_range;
mod saturating;
