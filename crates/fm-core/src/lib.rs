//! FailureMode core domain types.
//!
//! The compile-time security boundary is encoded as:
//! `UnredactedRun -> Redactor::scrub() -> RedactedRun`
//! Storage, sync, critics, and report exporters only accept `RedactedRun`.

mod answer_list;
mod contract;
mod dto;
mod identity;
mod not_stored;
mod otlp;
mod otlp_proto;
mod run;
mod taxonomy;
mod toolview;

pub use answer_list::*;
pub use contract::*;
pub use dto::*;
pub use identity::*;
pub use not_stored::*;
pub use otlp::*;
pub use otlp_proto::*;
pub use run::*;
pub use taxonomy::*;
pub use toolview::*;
