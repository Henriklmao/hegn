//! TUI application state machine and interactive settings form.
//!
//! - [`app`] — pure state machine, input translation and effects
//! - [`form`] — schema-driven editor for `config.toml` and per-VM `hegn.toml`
//!
//! Rendering lives in `hegn-tui-ui`; the terminal event loop lives in
//! `hegn-tui`.

pub mod app;
pub mod form;

pub use app::App;
