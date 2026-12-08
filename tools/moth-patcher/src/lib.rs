//! Library side of `moth-patcher`, so the transforms can be unit- and
//! integration-tested independently of the CLI.
pub mod gate;
pub mod pkg;

// Re-exported so tests/consumers reach the Mach-O helpers through this crate.
pub use moth_macho;
