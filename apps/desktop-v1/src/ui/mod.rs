//! Presentation helpers shared by the 1.0 chrome.
//!
//! Only the status surface lives here for now: the motion a status dot uses,
//! the pure precedence rules that pick its state, and the entity-backed dot
//! that repaints alone while an agent works. Feature state stays in `crate::app`
//! and the domain crates; these modules know nothing about workspaces or Git.

pub mod motion;
pub mod password_toggle;
pub mod status;
pub mod status_mark;
