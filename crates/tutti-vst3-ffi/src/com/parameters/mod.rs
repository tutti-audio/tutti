//! The parameter-change lists a plugin reads and writes through COM: the
//! host's input list and its queues, and the list a plugin's emitted changes
//! land in.

mod output_params;
mod param_changes;
mod param_queue;

use super::Lost;

pub(crate) use output_params::output_param_changes_ptr;
pub use output_params::{OutputParameterChangesImpl, OutputRead};
pub(crate) use param_changes::param_changes_ptr;
pub use param_changes::{Busy, ParamStaging, ParameterChangesImpl};
pub use param_queue::MIN_POINT_ROOM;
