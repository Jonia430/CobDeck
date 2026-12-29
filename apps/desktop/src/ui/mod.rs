//! Presentation helpers shared by the 1.0 chrome.
//!
//! The shared surfaces are status presentation, the entity-backed status dot,
//! and the LobeHub agent marks. Feature state stays in `crate::app` and the
//! domain crates; these modules know nothing about workspaces or Git.

pub mod agent_icon;
pub mod chrome;
pub mod copy_path;
pub mod drop_highlight;
pub mod motion;
pub mod password_toggle;
pub mod status;
pub mod status_mark;
