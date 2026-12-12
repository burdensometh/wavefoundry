mod compare;
mod fingerprint;
mod first;
mod gaps;
mod hunks;
mod inventory;
mod loss;
mod profile;
mod verify;

pub use compare::{compare, CompareReport, Difference, LaneComparison};
pub use fingerprint::{fingerprint, CaptureStamp, LaneStamp, NamedStamp};
pub use first::{
    first_difference, FirstDiffOutcome, FirstDiffReport, FirstDifference, ScanSide, Undetermined,
};
/// Convenience alias for [`first_difference`].
pub use first::first_difference as first_diff;
pub use gaps::{gaps, Gap, GapReport};
pub use hunks::{hunks, Hunk, HunkReport};
pub use inventory::{block_inventory, LaneInventory};
pub use loss::{loss, LaneLoss, LossReport};
pub use profile::{profile, FrameLoad, LaneProfile, StorageProfile};
pub use verify::{integrity, verify_prefix, IntegrityReport, PrefixState};
