//! Generic Web-to-MCP Record -> Refine -> Verify engine (ADR-0002 Phase 2).

pub mod record;
pub mod refine;
pub mod verify;

pub use record::{
    is_sensitive_header, is_static_asset, NetworkRecorder, RecordedExchange, RecordedRequest,
    RecordedResponse, RecorderSession,
};
pub use refine::{RefineOptions, Refiner};
pub use verify::{DeclarativeVerifier, DryRunRequestSummary, VerificationReport};
