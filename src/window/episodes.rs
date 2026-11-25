use super::{LaneSelection, WindowSweep};
use crate::channel::{State, Span};
use crate::index::{Archive, ReadWork};
use crate::{Error, Result};
use std::io::{Read, Seek};

const MAX_EPISODES: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EpisodeQuality {
    Complete,
    QueryBoundary,
    MaskedBoundary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Episode {
    pub span: Span,
    pub quality: EpisodeQuality,
}

#[derive(Debug)]
pub struct EpisodeReport {
    pub lane: String,
    pub high: Vec<Episode>,
    pub work: ReadWork,
}

#[derive(Clone, Copy)]
struct Pending {
    start: u64,
    preceding: Option<State>,
}

struct EpisodeCollector {
    start: u64,
    end: u64,
    minimum: u64,
    previous: Option<State>,
    pending: Option<Pending>,
    high: Vec<Episode>,
}

impl EpisodeCollector {
    fn new(span: Span, minimum: u64) -> Result<Self> {
        if minimum == 0 {
            return Err(Error::invalid("episode minimum must be positive"));
        }
        Ok(Self {
            start: span.start(),
            end: span.end(),
            minimum,
            previous: None,
            pending: None,
            high: Vec::new(),
        })
    }

    fn update(&mut self, tick: u64, state: State) -> Result<()> {
        if Some(state) == self.previous {
            return Ok(());
        }
        if let Some(episode) = self.pending.take() {
            self.complete(episode, tick, Some(state))?;
        }
        if state == State::High {
            self.pending = Some(Pending { start: tick, preceding: self.previous });
        }
        self.previous = Some(state);
        Ok(())
    }

    fn complete(&mut self, episode: Pending, tick: u64, next: Option<State>) -> Result<()> {
        let length = tick - episode.start;
        if length < self.minimum {
            return Ok(());
        }
        let quality = match (episode.preceding, next) {
            (None, _) | (_, None) => EpisodeQuality::QueryBoundary,
            (Some(State::Masked), _) | (_, Some(State::Masked)) => EpisodeQuality::MaskedBoundary,
            _ => EpisodeQuality::Complete,
        };
        if self.high.len() == MAX_EPISODES {
            return Err(Error::limit("episode result exceeds output budget"));
        }
        self.high.push(Episode { span: Span::from_length(episode.start, length)?, quality });
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<Episode>> {
        if let Some(pending) = self.pending.take() {
            if pending.start < self.start {
                return Err(Error::format("episode starts before the requested range"));
            }
            self.complete(pending, self.end, None)?;
        }
        Ok(self.high)
    }
}

/// Inspects observed high intervals using only in-window evidence. A
/// query-boundary result deliberately leaves the unseen endpoint unresolved.
pub fn episodes<R: Read + Seek>(
    archive: &mut Archive<R>,
    span: Span,
    lane: &str,
    minimum: u64,
) -> Result<EpisodeReport> {
    let mut collector = EpisodeCollector::new(span, minimum)?;
    let selection = LaneSelection::Names(vec![lane.to_owned()]);
    let mut readers = WindowSweep::open(archive, span, &selection)?;
    for block in readers.by_ref() {
        for run in block?.lanes[0].runs() {
            collector.update(run.span.start(), run.state)?;
        }
    }
    Ok(EpisodeReport { lane: lane.to_owned(), high: collector.finish()?, work: readers.work() })
}
