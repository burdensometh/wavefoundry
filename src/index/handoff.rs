//! Compatibility path for prefix inventory and handoff scanning.
//!
//! The canonical scanner lives in [`crate::index::prefix`] and the handoff
//! packaging in [`crate::handoff`]; this module re-exports the combined
//! recovery surface.
pub use crate::handoff::{
    fetch_prefix, fetch_prefix_inventory, handoff_archive, inventory_of, recover, seal_prefix,
    HandoffReport, PrefixWindow,
};
pub use crate::index::{
    coalesce_spans, scan_inventory, scan_prefix, PrefixInventory, PrefixIssue, PrefixReport,
    VerifiedBlock,
};
