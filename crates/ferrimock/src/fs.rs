//! Files, wherever they are.
//!
//! In a browser a path is a URL. The page says how to get one with
//! `read_with`, and a file named inside another is found beside it, as it
//! would be on a disk. A URL cannot be listed, so there are no directories.

#[cfg(not(target_family = "wasm"))]
pub use tokio::fs::{read, read_to_string};

/// The paths of what is in a directory.
#[cfg(not(target_family = "wasm"))]
pub async fn list(directory: &std::path::Path) -> std::io::Result<Vec<std::path::PathBuf>> {
    let mut entries = tokio::fs::read_dir(directory).await?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        paths.push(entry.path());
    }
    Ok(paths)
}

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

    pub fn list(directory: &Path) -> impl Future<Output = Result<Vec<PathBuf>>> {
        std::future::ready(Err(Error::new(
            ErrorKind::Unsupported,
            format!("{} is a URL, which cannot be listed", directory.display()),
        )))
    }
}

#[cfg(target_family = "wasm")]
pub use page::{Reader, list, read, read_to_string, read_with};
