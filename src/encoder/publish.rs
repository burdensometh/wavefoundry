use crate::{Error, Result};
use std::fs::{self, File, OpenOptions};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublishMode {
    CreateNew,
    Replace,
}

struct Temporary {
    path: PathBuf,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn create_temporary(parent: &Path) -> Result<(Temporary, File)> {
    for _ in 0..64 {
        let number = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let name = format!(".wavefoundry-{}-{number}.partial", std::process::id());
        let path = parent.join(name);

        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((Temporary { path }, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::conflict("could not reserve temporary output"))
}

pub fn publish<T>(
    destination: &Path,
    mode: PublishMode,
    write: impl FnOnce(&mut BufWriter<File>) -> Result<T>,
) -> Result<T> {
    if destination.file_name().is_none() {
        return Err(Error::invalid("output must be a file path"));
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (temporary, file) = create_temporary(parent)?;

    let mut writer = BufWriter::new(file);
    let outcome = write(&mut writer)?;
    use std::io::Write;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    drop(writer);

    match mode {
        PublishMode::Replace => fs::rename(&temporary.path, destination)?,
        PublishMode::CreateNew => {
            fs::hard_link(&temporary.path, destination).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    return Error::conflict(format!("output already exists: {}", destination.display()));
                }
                Error::Io(error)
            })?;
            fs::remove_file(&temporary.path)?;
        }
    }

    #[cfg(unix)]
    File::open(parent)?.sync_all()?;

    Ok(outcome)
}
