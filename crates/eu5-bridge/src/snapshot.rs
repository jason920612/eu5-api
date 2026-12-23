//! The GUI protocol uses fixed slots. Keep each save request isolated while
//! PolicyEngine holds the dispatch lock, even if the previous request timed out.
use eu5_core::{CoreError, Result};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::{sleep, Instant};

const SAVE_SLOT: &str = "eu5_api_snapshot.eu5";
const LOAD_SLOT: &str = "eu5_api_load_slot.eu5";

fn saves_dir(user_data: Option<&Path>) -> Result<PathBuf> {
    user_data
        .map(|u| u.join("save games"))
        .ok_or_else(|| CoreError::Config("Missing EU5 user data directory".into()))
}

pub(crate) fn stage_load(user_data: Option<&Path>, name: &str, id: &str) -> Result<()> {
    let dir = saves_dir(user_data)?;
    let src = dir.join(name);
    if !src.is_file() || src.metadata()?.len() == 0 {
        return Err(CoreError::NotFound(format!(
            "Missing or empty save: {name}"
        )));
    }
    if name.eq_ignore_ascii_case(LOAD_SLOT) {
        return Err(CoreError::Validation(format!(
            "Reserved bridge slot: {name}"
        )));
    }
    // The GUI must load from its fixed name. Protect any pre-existing
    // file there and never fall back to an earlier slot on copy failure.
    let mut source = fs::File::open(src)?;
    retire_slot(&dir, LOAD_SLOT, id)?;
    let mut dest = fs::File::create_new(dir.join(LOAD_SLOT))?;
    if io::copy(&mut source, &mut dest)? != source.metadata()?.len() {
        return Err(CoreError::Bridge("Incomplete snapshot copy".into()));
    }
    dest.sync_all()?;
    Ok(())
}

pub(crate) fn prepare_save(user_data: Option<&Path>, name: &str, id: &str) -> Result<PathBuf> {
    if name.eq_ignore_ascii_case(SAVE_SLOT) || name.eq_ignore_ascii_case(LOAD_SLOT) {
        return Err(CoreError::Validation(format!(
            "Reserved bridge slot: {name}"
        )));
    }
    let dir = saves_dir(user_data)?;
    fs::create_dir_all(&dir)?;
    retire_slot(&dir, SAVE_SLOT, id)?;
    Ok(dir)
}

fn retire_slot(dir: &Path, name: &str, id: &str) -> Result<()> {
    let slot = dir.join(name);
    // Preserve any orphan from a previous session without offering it to
    // auto-load as a fresh checkpoint. Only an absent slot is safe to reuse.
    match fs::symlink_metadata(&slot) {
        Ok(meta) if meta.is_file() => {
            fs::hard_link(&slot, dir.join(format!("{name}.{id}.bak")))?;
            fs::remove_file(&slot)?;
        }
        Ok(_) => return Err(CoreError::Validation("Invalid bridge save slot".into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn open_snapshot(slot: &Path) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    // EU5 can ACK while its background writer still holds the save open.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(0x1 | 0x4); // FILE_SHARE_READ | FILE_SHARE_DELETE
    }
    let mut file = opts.open(slot)?;
    let mut header = [0; 32];
    file.read_exact(&mut header)?;
    if !header.starts_with(b"SAV03") || file.metadata()?.len() <= header.len() as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Incomplete EU5 save",
        ));
    }
    Ok(file)
}

pub(crate) async fn publish(
    dir: &Path,
    requested: &str,
    id: &str,
    timeout: Duration,
) -> Result<String> {
    let slot = dir.join(SAVE_SLOT);
    let deadline = Instant::now() + timeout;
    let mut previous = None;
    loop {
        let current = match fs::symlink_metadata(&slot) {
            Ok(meta) if meta.is_file() && meta.len() > 32 => Some((meta.len(), meta.modified()?)),
            Ok(_) => None,
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if current.is_some() && previous == current {
            if let Ok(_reader) = open_snapshot(&slot) {
                // Unlike rename, hard_link atomically fails when the destination
                // exists. Never remove an old checkpoint to publish a new one.
                let mut name = requested.to_string();
                if let Err(e) = fs::hard_link(&slot, dir.join(&name)) {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                    let stem = requested.trim_end_matches(".eu5");
                    name = format!("{stem}_{id}.eu5");
                    fs::hard_link(&slot, dir.join(&name))?;
                }
                fs::remove_file(&slot)?;
                return Ok(name);
            }
        }
        previous = current;
        if Instant::now() >= deadline {
            return Err(CoreError::Bridge(format!(
                "No complete, stable EU5 save appeared for {requested} before timeout"
            )));
        }
        sleep(Duration::from_millis(150)).await;
    }
}
