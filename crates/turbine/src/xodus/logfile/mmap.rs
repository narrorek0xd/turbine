//! Read-only memory maps of closed (immutable) `.xd` files.
//!
//! The only place in `turbine::xodus` allowed to use `unsafe`; every block
//! carries a `// SAFETY:` comment.
#![allow(unsafe_code)]
