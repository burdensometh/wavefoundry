//! Compatibility path for the interrupted-recording handoff workflow.
//!
//! The canonical implementation lives at [`crate::handoff`]; this module
//! re-exports it alongside the other audit/recovery entry points.
pub use crate::handoff::{
    fetch_prefix, fetch_prefix_inventory, handoff_archive, inventory_of, recover, seal_prefix,
    HandoffReport, PrefixWindow,
};
