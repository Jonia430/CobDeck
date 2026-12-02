//! The terminal frame renderer now lives in `cob-terminal-ui` (KIT-5), so the
//! 1.0 shell can paint the same `cob_term::Frame` snapshots without copying the
//! shaping and paint cache. Re-exported here to keep the 0.x module path.

pub use cob_terminal_ui::*;
