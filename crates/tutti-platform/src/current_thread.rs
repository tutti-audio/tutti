//! What the calling thread's OS state decides: the scheduling priority it asks for, whether
//! it is the process's main thread, and the FPU's subnormal handling.

mod denormals;
mod main_thread;
mod priority;

pub use denormals::with_no_denormals;
pub use main_thread::MainThreadMarker;
pub use priority::{PriorityOutcome, PriorityRequest, Scheduling, request_priority};
