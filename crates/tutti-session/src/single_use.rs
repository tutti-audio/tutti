//! The handles a node takes whole, once: a [`Capture`](crate::Capture)'s ring and a
//! [`LoadedPlugin`](crate::LoadedPlugin)'s plugin. A patch refuses a handle that is
//! spent or declared under two keys before anything changes.

use crate::PatchError;

/// A handle a node takes once: a clone is the same handle, and the first node to
/// take it spends it.
pub(crate) trait SingleUse {
    /// Whether a node took the handle already.
    fn is_spent(&self) -> bool;

    /// Whether `other` is this handle.
    fn is(&self, other: &Self) -> bool;
}

/// Refuses a patch whose `declared` handles (each with its key, the keys a node
/// would take them for) include one declared under two keys or one that is
/// spent. The twice check comes first, so a duplicate names both keys.
pub(crate) fn check_single_use<'a, K: Clone + 'a, H: SingleUse + 'a>(
    declared: impl IntoIterator<Item = (&'a K, &'a H)>,
) -> Result<(), PatchError<K>> {
    let mut seen: Vec<(&K, &H)> = Vec::new();
    for (key, handle) in declared {
        if let Some((first, _)) = seen.iter().find(|(_, known)| known.is(handle)) {
            return Err(PatchError::DeclaredTwice {
                first: (*first).clone(),
                second: key.clone(),
            });
        }
        if handle.is_spent() {
            return Err(PatchError::Spent(key.clone()));
        }
        seen.push((key, handle));
    }
    Ok(())
}
