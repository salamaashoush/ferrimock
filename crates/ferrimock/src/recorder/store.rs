//! Where interactions are kept until a recording ends
//!
//! A recording of an afternoon does not fit in memory, and one whose process was killed
//! should not be lost. Once there is a file to write, each interaction is a line of a
//! journal next to it. The recording itself is written from the journal at the end, when
//! everything is known that one request says of another.

use super::types::RecordedInteraction;
use crate::Result;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// What a journal is called: `session.har.journal`.
pub(super) const EXTENSION: &str = "journal";

pub(super) struct Store(parking_lot::Mutex<Kept>);

enum Kept {
    Memory(Vec<RecordedInteraction>),
    Journal {
        file: File,
        path: PathBuf,
        count: usize,
    },
}

impl Store {
    pub(super) fn new() -> Self {
        Self(parking_lot::Mutex::new(Kept::Memory(Vec::new())))
    }

    /// Keep what comes from now on, and what there is, in a journal for `target`.
    pub(super) fn journal(&self, target: &Path) -> Result<()> {
        let mut name = target.as_os_str().to_owned();
        name.push(".");
        name.push(EXTENSION);
        let path = PathBuf::from(name);
        let mut kept = self.0.lock();
        let mut file = File::create(&path)?;
        let known = match &*kept {
            Kept::Memory(known) => known.as_slice(),
            Kept::Journal { .. } => &[],
        };
        for interaction in known {
            write_line(&mut file, interaction)?;
        }
        let count = known.len();
        *kept = Kept::Journal { file, path, count };
        Ok(())
    }

    pub(super) fn append(&self, interaction: RecordedInteraction) -> Result<()> {
        match &mut *self.0.lock() {
            Kept::Memory(known) => known.push(interaction),
            Kept::Journal { file, count, .. } => {
                write_line(file, &interaction)?;
                *count += 1;
            }
        }
        Ok(())
    }

    pub(super) fn count(&self) -> usize {
        match &*self.0.lock() {
            Kept::Memory(known) => known.len(),
            Kept::Journal { count, .. } => *count,
        }
    }

    /// All of them, in the order they were asked for.
    pub(super) fn all(&self) -> Result<Vec<RecordedInteraction>> {
        let mut all = match &*self.0.lock() {
            Kept::Memory(known) => known.clone(),
            Kept::Journal { path, .. } => read_journal(path)?,
        };
        // They are kept as they were answered, and a slow answer comes late. The sort is
        // stable, so that two of one moment stay as they came.
        all.sort_by_key(|interaction| interaction.timestamp);
        Ok(all)
    }

    pub(super) fn clear(&self) -> Result<()> {
        match &mut *self.0.lock() {
            Kept::Memory(known) => known.clear(),
            Kept::Journal { file, path, count } => {
                *file = File::create(path)?;
                *count = 0;
            }
        }
        Ok(())
    }

    /// The recording is written: go on in memory, with what there is, and drop the journal.
    pub(super) fn close(&self) -> Result<()> {
        let mut kept = self.0.lock();
        if let Kept::Journal { path, .. } = &*kept {
            let path = path.clone();
            let known = read_journal(&path)?;
            *kept = Kept::Memory(known);
            std::fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn write_line(file: &mut File, interaction: &RecordedInteraction) -> Result<()> {
    let mut line = serde_json::to_vec(interaction)?;
    line.push(b'\n');
    file.write_all(&line)?;
    Ok(())
}

/// The interactions of a journal, also of one whose process was killed: a last line that
/// was cut short is left out.
pub(super) fn read_journal(path: &Path) -> Result<Vec<RecordedInteraction>> {
    let mut all = Vec::new();
    let mut lines = BufReader::new(File::open(path)?).split(b'\n').peekable();
    while let Some(line) = lines.next() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice(&line) {
            Ok(interaction) => all.push(interaction),
            Err(_) if lines.peek().is_none() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(all)
}
