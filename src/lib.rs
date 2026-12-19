//! JOONS 3.0 - JOONS Link 261219
//!
//! Thin client for the existing JOONS phone app (APK unchanged).
//! The phone polls an HTTPS relay; this module submits one job to
//! that relay and polls for its result, returning the phone's
//! answer unchanged. No ranking, filtering or rewriting. Direct
//! connection (phone to the Seattle relay) is the default route;
//! pointing `JOONS_LINK_ENDPOINT` at a BRAIN relay is the fallback.

pub mod mcp;
pub mod tools;

pub const PRODUCT: &str = "JOONS 3.0";
pub const MODULE: &str = "JOONS Link 261219";
pub const REVISION: &str = "261219";
pub const SCHEMA_VERSION: u32 = 1;
pub const BUILD_COMMIT: &str = env!("JOONS_BUILD_COMMIT");
