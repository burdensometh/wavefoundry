mod activity;
mod bus;
mod coincidence;
mod derive;
mod edges;
mod episodes;
mod gate;
mod latency;
mod pulse;
mod query;
mod stability;
mod weave;
mod sweep;

pub use derive::{concatenate, join, retime, shift, write_clip};
pub use edges::{edges, high_fragments, Edge, PulseFragment};
pub use episodes::{episodes, Episode, EpisodeQuality, EpisodeReport};
pub use gate::{gate, CombineMode, GateOptions, GateReport};
pub use latency::{latency, Exchange, LatencyReport, Outcome};
pub use pulse::{
    analyze_capture, find_pulses, pulses, pulses_for_lane, recover_pulses, reconstruct_pulses,
    Pulse, PulseQuery, PulseReport, PulseStatus,
};
pub use query::{fetch, LaneSelection, Window};
pub use stability::{stability, Region, Stability, StabilityReport};
pub use weave::{weave, Weave};
pub use activity::{activity, Activity, ActivityBucket, ActivityReport, MAX_BUCKETS};
pub use bus::{sample_bus, BusReport, BusWord, Strobe};
pub use coincidence::{coincidence, Coincidence, CoincidenceReport, ConsensusInterval};
pub use sweep::{Change, ChangeSweep, DecodedBlock, WindowSweep};
