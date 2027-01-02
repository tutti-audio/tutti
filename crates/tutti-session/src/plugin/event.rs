//! What happens to a plugin.

use std::error::Error as StdError;
use std::sync::Arc;

use tutti_plugin::Error;
use tutti_plugin_slot::Setting;
use tutti_plugin_slot::tutti_plugin_types::Notice;
use tutti_timeline::tutti_units::Losses;

/// What happened to a plugin, in an [`Event::Plugin`](crate::Event::Plugin).
///
/// The event has the key that a patch has the plugin under. Until a patch has it, what asks
/// something of the app is kept and sent then: [`Ended`](Self::Ended), [`Failed`](Self::Failed)
/// and [`NotRemade`](Self::NotRemade). The rest is not sent. Why a load failed is also what its
/// task, or [`Plugin::ready`](crate::Plugin::ready), says.
///
/// # Examples
///
/// ```no_run
/// use tutti_session::{Event, PluginEvent};
///
/// # fn example(session: tutti_session::Session) {
/// let mut events = session.events();
/// while let Some(event) = events.wait_next() {
///     if let Event::Plugin { id, event: PluginEvent::Ended(error), .. } = event {
///         println!("the plugin under {id} ended: {error}");
///     }
/// }
/// # }
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum PluginEvent {
    /// The plugin is loaded and can play, and its parameters have their names.
    Loaded,
    /// The plugin's process ended. Its node is silent, or passes its input on, and nothing of the
    /// project is lost. [`Plugin::reload`](crate::Plugin::reload) loads it again.
    Ended(Error),
    /// The plugin did not load, or did not restart.
    Failed(Error),
    /// The plugin refused a value or a setting.
    Refused(Setting, Error),
    /// What the plugin said, such as that its latency changed or that its state did.
    Notice(Notice),
    /// The knobs have the values that the plugin has now, some of which it changed by itself.
    ValuesRead,
    /// The plugin changed its ports or parameters, and its node could not be made again, for
    /// example as a wire no longer fits. The node stays as it was, and silent, until a patch says
    /// what is to be.
    NotRemade(Arc<dyn StdError + Send + Sync>),
    /// Events of the plugin were lost, as they were not read in time.
    Lost(Losses),
}

impl PluginEvent {
    /// Whether the app has something to do about it.
    pub(super) fn is_kept_until_patched(&self) -> bool {
        matches!(self, Self::Ended(_) | Self::Failed(_) | Self::NotRemade(_))
    }
}
