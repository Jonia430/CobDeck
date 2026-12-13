//! libghostty-vt terminal backend.
//!
//! `sys` is the hand-written C ABI; `terminal` adapts it to the same public
//! terminal contract. Only this module may contain `unsafe`
//! FFI plumbing; the rest of the crate stays pure.

pub mod keys;
pub mod sys;
pub mod terminal;
