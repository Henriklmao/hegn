//! ANSI-aware scrollback buffer for the VM serial console.
//!
//! - [`buffer`] — the scrollback lines and their ANSI/control handling
//! - [`utf8`] — decoding of chunks that may split a UTF-8 character
//! - [`encode_key`] — raw-mode key encoding for console input

mod buffer;
mod encode_key;
mod utf8;

pub use buffer::{DEFAULT_SCROLLBACK, MAX_LINE_BYTES, TerminalBuffer};
pub use encode_key::encode_key;
