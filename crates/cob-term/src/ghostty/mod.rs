//! libghostty-vt backend (feature `vt-ghostty`).
//!
//! `sys` is the hand-written C ABI; `terminal` adapts it to the same public
//! contract as the alacritty backend. Only this module may contain `unsafe`
//! FFI plumbing; the rest of the crate stays pure.

pub mod keys;
pub mod sys;
pub mod terminal;
