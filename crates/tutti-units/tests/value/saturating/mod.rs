//! The range-checked units that saturate through `Unit::from_raw`: one file per type, `StereoWidth` and `Elevation` together in `spatial_range`, `Spread`, `Resonance`, `Mix` and `Feedback` in `zero_to_one_range`.

mod balance_range;
mod bit_depth_range;
mod cents_span_range;
mod count_in_beats_range;
mod count_in_seconds_range;
mod hold_factor_range;
mod metres_range;
mod modulation_index_range;
mod normalized_range;
mod pan_range;
mod playback_rate_range;
mod sample_span_range;
mod spatial_range;
mod zero_to_one_range;
