//! Recovery API alias for the interrupted-recording handoff workflow.
//!
//! The canonical implementation lives in [`crate::handoff`]; this module exists
//! so the capability is discoverable under the recovery name used by operators
//! and tooling.
//!
//! ```no_run
//! use wavefoundry::recovery::{handoff_archive, inventory_of};
//! use wavefoundry::encoder::PublishMode;
//!
//! # fn main() -> Result<(), wavefoundry::Error> {
//! let inventory = inventory_of("stopped.wfv")?;
//! println!("verified frames: {}", inventory.frame_count());
//! handoff_archive("stopped.wfv", "handoff.wfv", PublishMode::CreateNew)?;
//! # Ok(())
//! # }
//! ```

pub use crate::handoff::{
    fetch_prefix, fetch_prefix_inventory, handoff_archive, inventory_of, recover, seal_prefix,
    HandoffReport, PrefixWindow,
};
pub use crate::index::{
    coalesce_spans, scan_inventory, scan_prefix, PrefixInventory, PrefixIssue, PrefixReport,
    VerifiedBlock,
};
