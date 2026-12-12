use super::{FrameWriter, Header, PackReport};
use crate::channel::{Capture, Span};
use crate::index::{Archive, ReadWork};
use crate::window::{fetch, LaneSelection};
use crate::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordingState {
    Recording,
    Paused,
    Failed,
    Closed,
}

#[derive(Clone, Copy, Debug)]
pub struct RecordingPolicy {
    /// Number of complete blocks between filesystem durability calls.
    pub flush_every: u32,
}

impl Default for RecordingPolicy {
    fn default() -> Self {
        Self { flush_every: 1 }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RecordingReport {
    pub state: RecordingState,
    pub last_confirmed: Option<PackReport>,
    pub progress: PackReport,
}

pub struct Recorder {
    writer: Option<FrameWriter<File>>,
    header: Header,
    state: RecordingState,
    confirmed: Option<PackReport>,
    progress: PackReport,
    since_flush: u32,
    policy: RecordingPolicy,
}

impl Recorder {
    pub fn open(path: &Path, header: Header, policy: RecordingPolicy) -> Result<Self> {
        if policy.flush_every == 0 {
            return Err(Error::invalid("recording flush interval must be positive"));
        }
        let file = OpenOptions::new().write(true).create_new(true).open(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::conflict(format!("recording path already exists: {}", path.display()))
            } else {
                Error::Io(error)
            }
        })?;
        let mut writer = FrameWriter::begin(file, header.clone())?;
        let progress = writer.drain()?;

        #[cfg(unix)]
        {
            let parent = path.parent().filter(|path| !path.as_os_str().is_empty());
            let parent = parent.unwrap_or_else(|| Path::new("."));
            File::open(parent)?.sync_all()?;
        }

        Ok(Self {
            writer: Some(writer),
            header,
            state: RecordingState::Recording,
            confirmed: None,
            progress,
            since_flush: 0,
            policy,
        })
    }

    pub fn report(&self) -> RecordingReport {
        RecordingReport {
            state: self.state,
            last_confirmed: self.confirmed,
            progress: self.progress,
        }
    }

    pub fn span_to_record(&self) -> Result<Option<Span>> {
        let block = self.progress.blocks;
        if block == self.header.block_count() {
            return Ok(None);
        }
        self.header.block_span(block).map(Some)
    }

    pub fn write(&mut self, capture: &Capture) -> Result<RecordingReport> {
        if self.state != RecordingState::Recording {
            return Err(Error::conflict("recorder is not accepting a new block"));
        }

        let writer = self.writer.as_mut().expect("recording retains a writer");
        match writer.push_capture(capture) {
            Ok(_) => {
                self.progress = writer.report();
                self.since_flush += 1;
                if self.since_flush >= self.policy.flush_every {
                    self.flush_confirmed()?;
                }
                Ok(self.report())
            }
            Err(error @ Error::Io(_)) => {
                self.state = RecordingState::Failed;
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub fn flush_confirmed(&mut self) -> Result<RecordingReport> {
        if self.state != RecordingState::Recording {
            return Err(Error::conflict("recorder is not active"));
        }

        let writer = self.writer.as_mut().expect("recording retains a writer");
        let result = writer.drain().and_then(|report| {
            writer.get_ref().sync_data()?;
            Ok(report)
        });
        match result {
            Ok(report) => {
                self.confirmed = Some(report);
                self.since_flush = 0;
                Ok(self.report())
            }
            Err(error) => {
                self.state = RecordingState::Failed;
                Err(error)
            }
        }
    }

    pub fn pause(mut self) -> Result<RecordingReport> {
        self.flush_confirmed()?;
        self.state = RecordingState::Paused;
        Ok(self.report())
    }

    pub fn close(mut self) -> Result<RecordingReport> {
        if self.state != RecordingState::Recording {
            return Err(Error::conflict("recorder is not active"));
        }
        let writer = self.writer.take().expect("recording retains a writer");
        let (file, progress) = writer.seal()?;
        file.sync_all()?;
        self.state = RecordingState::Closed;
        self.progress = progress;
        self.confirmed = Some(progress);
        Ok(self.report())
    }
}

pub fn replay<R: Read + Seek>(
    source: &mut Archive<R>,
    span: Span,
    selection: &LaneSelection,
    path: &Path,
    block_ticks: u64,
    limit: Option<u32>,
    policy: RecordingPolicy,
) -> Result<(RecordingReport, ReadWork)> {
    source.route(span)?;
    let schema = source.header().schema();
    let schema = schema.selected(&selection.choose(schema)?)?;
    let header = Header::new(schema, span, block_ticks)?;
    if limit.is_some_and(|max| max > header.block_count()) {
        return Err(Error::invalid("record limit exceeds the number of frames in the capture"));
    }

    let mut recorder = Recorder::open(path, header, policy)?;
    let mut work = ReadWork::default();
    while let Some(block) = recorder.span_to_record()? {
        if Some(recorder.report().progress.blocks) == limit {
            break;
        }
        let next = fetch(source, block, selection)?;
        recorder.write(&next.capture)?;
        work.combine(next.work);
    }

    let final_state = if limit.is_some() { recorder.pause()? } else { recorder.close()? };
    Ok((final_state, work))
}
