//! Opaque identities for layout-owned objects.
//!
//! Layouts persist across restarts and are shared by several workspaces and
//! hosts in one window. A resettable numeric counter therefore cannot be the
//! authority for uniqueness: an older workspace can lower the counter and the
//! next pane can replace an existing pane in `CobDeckApp::panes`.

use uuid::Uuid;

/// A readable discriminator plus a random UUID. The prefix is only for logs
/// and layout diagnostics; identity comes from the UUID.
pub(super) fn new_layout_id(prefix: char) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn generated_layout_ids_are_unique_and_keep_their_kind_prefix() {
        let mut pane_ids = HashSet::new();
        let mut tab_ids = HashSet::new();
        let mut split_ids = HashSet::new();

        for _ in 0..1024 {
            let pane = new_layout_id('p');
            let tab = new_layout_id('t');
            let split = new_layout_id('s');
            assert!(pane.starts_with("p-"));
            assert!(tab.starts_with("t-"));
            assert!(split.starts_with("s-"));
            assert!(pane_ids.insert(pane));
            assert!(tab_ids.insert(tab));
            assert!(split_ids.insert(split));
        }
    }
}
