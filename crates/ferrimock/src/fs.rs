//! Files, wherever they are.
//!
//! In a browser a path is a URL. The page says how to get one with
//! `read_with`, and a file named inside another is found beside it, as it
//! would be on a disk. A URL cannot be listed, so there are no directories.

#[cfg(not(target_family = "wasm"))]
pub use tokio::fs::{read, read_to_string};

/// The paths of what is in a directory, by name: which file comes first decides between
/// their mocks, and a disk gives them in any order.
#[cfg(not(target_family = "wasm"))]
pub async fn list(directory: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut entries = tokio::fs::read_dir(directory).await?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        paths.push(entry.path());
    }
    paths.sort_unstable();
    Ok(paths)
}

/// What is known of a file without reading it.
pub struct Known {
    pub size: u64,
    /// In seconds since 1970.
    pub modified: i64,
    /// Another number for each time that it was written.
    pub stamp: u128,
}

#[cfg(all(not(target_family = "wasm"), feature = "engine"))]
mod disk {
    use std::io::Result;
    use std::ops::Range;
    use std::path::{Path, PathBuf};
    use std::time::UNIX_EPOCH;

    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

    use super::Known;
    use crate::types::BodyStream;

    /// `None` where a file says nothing of itself, as at a URL.
    pub async fn stat(path: &Path) -> Result<Option<Known>> {
        let held = tokio::fs::metadata(path).await?;
        let since = held.modified()?.duration_since(UNIX_EPOCH);
        let since = since.unwrap_or_default();
        Ok(Some(Known {
            size: held.len(),
            modified: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            stamp: since.as_nanos(),
        }))
    }

    pub async fn is_folder(path: &Path) -> bool {
        tokio::fs::metadata(path)
            .await
            .is_ok_and(|held| held.is_dir())
    }

    async fn open(path: &Path, range: &Range<u64>) -> Result<tokio::io::Take<tokio::fs::File>> {
        let mut file = tokio::fs::File::open(path).await?;
        if range.start > 0 {
            file.seek(std::io::SeekFrom::Start(range.start)).await?;
        }
        Ok(file.take(range.end - range.start))
    }

    /// A part of a file in pieces, the next of which is read when there is room.
    pub async fn stream(path: &Path, range: Range<u64>, piece: usize) -> Result<BodyStream> {
        let mut file = open(path, &range).await?;
        file.get_mut().set_max_buf_size(piece);
        let (sender, stream) = BodyStream::new(None);
        tokio::spawn(async move {
            loop {
                let mut held = bytes::BytesMut::with_capacity(piece);
                let next = match file.read_buf(&mut held).await {
                    Ok(0) => return,
                    Ok(_) => Ok(held.freeze()),
                    Err(e) => Err(e),
                };
                let is_over = next.is_err();
                if sender.send(next).await.is_err() || is_over {
                    return;
                }
            }
        });
        Ok(stream)
    }

    pub async fn read_range(path: &Path, range: Range<u64>) -> Result<Vec<u8>> {
        let size = usize::try_from(range.end - range.start).unwrap_or(0);
        let mut out = Vec::with_capacity(size);
        open(path, &range).await?.read_to_end(&mut out).await?;
        Ok(out)
    }

    /// The file at `relative` in `folder`, or the `index.html` of a folder there.
    /// A link that leads out of it finds nothing.
    pub fn find_now(folder: &Path, relative: &Path) -> Option<PathBuf> {
        let folder = folder.canonicalize().ok()?;
        let mut path = folder.join(relative).canonicalize().ok()?;
        if path.is_dir() {
            path = path.join("index.html").canonicalize().ok()?;
        }
        (path.starts_with(&folder) && path.is_file()).then_some(path)
    }

    /// [`find_now`] beside whatever else there is to do.
    pub async fn find(folder: &Path, relative: &Path) -> Option<PathBuf> {
        let (folder, relative) = (folder.to_path_buf(), relative.to_path_buf());
        let finding = tokio::task::spawn_blocking(move || find_now(&folder, &relative));
        finding.await.ok()?
    }
}

#[cfg(all(not(target_family = "wasm"), feature = "engine"))]
pub use disk::{find, find_now, is_folder, read_range, stat, stream};

#[cfg(target_family = "wasm")]
mod page {
    use std::cell::RefCell;
    use std::io::{Error, ErrorKind, Result};
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::rc::Rc;

    use send_wrapper::SendWrapper;

    /// Gets what is at a path, or says why it cannot.
    pub type Reader =
        dyn Fn(String) -> Pin<Box<dyn Future<Output = std::result::Result<Vec<u8>, String>>>>;

    thread_local! {
        static READER: RefCell<Option<Rc<Reader>>> = const { RefCell::new(None) };
    }

    /// Read files with `reader` from now on.
    pub fn read_with(reader: Rc<Reader>) {
        READER.with(|held| *held.borrow_mut() = Some(reader));
    }

    pub async fn read(path: impl AsRef<Path>) -> Result<Vec<u8>> {
        let path = path.as_ref().to_string_lossy().into_owned();
        // A page has one thread, so nothing it waits for changes hands.
        let reading = READER.with(|held| {
            let held = held.borrow();
            held.as_ref()
                .map(|reader| SendWrapper::new(reader(path.clone())))
        });
        let Some(reading) = reading else {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("nothing here can read {path}"),
            ));
        };
        reading
            .await
            .map_err(|why| Error::new(ErrorKind::NotFound, format!("{path}: {why}")))
    }

    pub async fn read_to_string(path: impl AsRef<Path>) -> Result<String> {
        String::from_utf8(read(path).await?)
            .map_err(|error| Error::new(ErrorKind::InvalidData, error))
    }

    pub fn stat(_: &Path) -> impl Future<Output = Result<Option<super::Known>>> {
        std::future::ready(Ok(None))
    }

    /// Only the way it is written tells a folder at a URL.
    pub fn is_folder(path: &Path) -> impl Future<Output = bool> {
        std::future::ready(path.to_string_lossy().ends_with('/'))
    }

    pub async fn read_range(path: &Path, range: std::ops::Range<u64>) -> Result<Vec<u8>> {
        let at = |place: u64| usize::try_from(place).unwrap_or(usize::MAX);
        let mut held = read(path).await?;
        held.truncate(at(range.end));
        Ok(held.split_off(at(range.start).min(held.len())))
    }

    pub async fn stream(
        path: &Path,
        range: std::ops::Range<u64>,
        _: usize,
    ) -> Result<crate::types::BodyStream> {
        let all = read_range(path, range).await?;
        let (sender, stream) = crate::types::BodyStream::new(None);
        // There is room for one before anybody reads.
        let _ = sender.try_send(Ok(all.into()));
        Ok(stream)
    }

    /// Whether there is something can only be told by getting it.
    pub async fn find(folder: &Path, relative: &Path) -> Option<PathBuf> {
        let path = if relative.as_os_str().is_empty() {
            folder.join("index.html")
        } else {
            folder.join(relative)
        };
        read(&path).await.ok().map(|_| path)
    }

    pub fn list(directory: &Path) -> impl Future<Output = Result<Vec<PathBuf>>> {
        std::future::ready(Err(Error::new(
            ErrorKind::Unsupported,
            format!("{} is a URL, which cannot be listed", directory.display()),
        )))
    }
}

#[cfg(target_family = "wasm")]
pub use page::{
    Reader, find, is_folder, list, read, read_range, read_to_string, read_with, stat, stream,
};
