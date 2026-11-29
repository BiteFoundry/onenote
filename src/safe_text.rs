//! Terminal and agent safe-output sanitization for untrusted external text.
//!
//! Delegated to [`bitefoundry_runtime::safe_text`].

pub use bitefoundry_runtime::safe_text::{
    escape_like, sanitize_terminal_inline, sanitize_terminal_text,
};
