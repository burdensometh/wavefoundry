mod archive;
mod directory;
pub mod handoff;
mod prefix;

pub use archive::{Archive, ReadWork};
pub use directory::{BlockEntry, MAX_BLOCKS};
pub use handoff::{
    fetch_prefix, fetch_prefix_inventory, handoff_archive, inventory_of, recover, seal_prefix,
    HandoffReport, PrefixWindow,
};
pub use prefix::{
    coalesce_spans, scan_inventory, scan_prefix, PrefixInventory, PrefixIssue, PrefixReport,
    VerifiedBlock,
};

pub(crate) use directory::encode_directory;
