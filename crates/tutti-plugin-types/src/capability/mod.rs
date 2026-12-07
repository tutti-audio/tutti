//! What a plugin offers beyond the neutral surface, and why it may not.
//!
//! An ability is one thing a format's plugin can do that the others cannot
//! (CLAP's transport requests). The app asks a loaded plugin for it as a
//! facet, and a plugin that cannot give it answers [`Absent`], saying which
//! of three reasons it is.

/// An ability a plugin may offer: the name an [`Absent`] answer carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AbilityId {
    /// A CLAP instance's transport requests (`clap.transport-control`).
    #[error("clap.transport-control")]
    ClapTransportControl,
}

/// Why a plugin gave no facet of an ability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Absent {
    /// The plugin's format has no such thing: the extension is not
    /// expressible in it.
    #[error("{ability} is not expressible in the {format} format")]
    NotExpressible {
        /// What was asked.
        ability: AbilityId,
        /// The plugin's format, as [`PluginClass::format_name`](crate::PluginClass::format_name) names it.
        format: &'static str,
    },
    /// A facet of the ability is alive: it has one taker, and the taker has
    /// not dropped it.
    #[error("{0} has a facet alive already")]
    Taken(AbilityId),
    /// The plugin's format has the ability, and the hosting that loaded the
    /// plugin built nothing to carry it.
    #[error("the hosting built no {0}")]
    Unbuilt(AbilityId),
}
