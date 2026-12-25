//! Reads the files of a GTFS archive.

use crate::error::TransitError;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use zip::result::ZipError;
use zip::ZipArchive;

// Limits against archives that unpack to more than the memory.
const MAX_ENTRIES: usize = 256;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

pub struct Feed {
    archive: ZipArchive<File>,
    bytes_read: u64,
}

/// One row with access by column name.
pub struct Row<'a> {
    columns: &'a csv::StringRecord,
    values: &'a csv::StringRecord,
}

impl<'a> Row<'a> {
    /// Trimmed value, `None` if the column is missing or empty.
    pub fn get(&self, column: &str) -> Option<&'a str> {
        let i = self.columns.iter().position(|c| c == column)?;
        self.values.get(i).map(str::trim).filter(|v| !v.is_empty())
    }

    pub fn parse<T: std::str::FromStr>(&self, column: &str) -> Option<T> {
        self.get(column)?.parse().ok()
    }
}

impl Feed {
    pub fn open(path: &Path) -> Result<Self, TransitError> {
        let archive = ZipArchive::new(File::open(path)?)
            .map_err(|e| TransitError::Gtfs(format!("invalid zip: {e}")))?;
        if archive.len() > MAX_ENTRIES {
            return Err(TransitError::Gtfs(format!(
                "the archive has {} files, more than {MAX_ENTRIES}",
                archive.len()
            )));
        }
        Ok(Self {
            archive,
            bytes_read: 0,
        })
    }

    /// Calls `visit` for each row of a file that must exist and have the given columns.
    pub fn read(
        &mut self,
        name: &str,
        required: &[&str],
        visit: impl FnMut(&Row),
    ) -> Result<(), TransitError> {
        if self.read_optional(name, required, visit)? {
            Ok(())
        } else {
            Err(TransitError::Gtfs(format!("{name} is missing")))
        }
    }

    /// Returns false if the file does not exist. Unreadable rows are skipped.
    pub fn read_optional(
        &mut self,
        name: &str,
        required: &[&str],
        mut visit: impl FnMut(&Row),
    ) -> Result<bool, TransitError> {
        let failed = |problem: String| TransitError::Gtfs(format!("{name}: {problem}"));
        let entry = match self.archive.by_name(name) {
            Ok(entry) => entry,
            Err(ZipError::FileNotFound) => return Ok(false),
            Err(e) => return Err(failed(e.to_string())),
        };
        // The size in the header of the archive cannot be trusted.
        let limit = MAX_FILE_BYTES.min(MAX_TOTAL_BYTES - self.bytes_read);
        let mut bytes = Vec::new();
        entry.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(failed(format!("larger than {limit} bytes")));
        }
        self.bytes_read += bytes.len() as u64;

        // Some feeds start with a byte order mark.
        let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let mut reader = csv::ReaderBuilder::new().flexible(true).from_reader(text);
        let mut columns = reader.headers().map_err(|e| failed(e.to_string()))?.clone();
        columns.trim();
        if let Some(missing) = required.iter().find(|c| !columns.iter().any(|h| h == **c)) {
            return Err(failed(format!("column {missing} is missing")));
        }
        let mut values = csv::StringRecord::new();
        loop {
            match reader.read_record(&mut values) {
                Ok(true) => visit(&Row {
                    columns: &columns,
                    values: &values,
                }),
                Ok(false) => return Ok(true),
                Err(_) if reader.is_done() => return Ok(true),
                Err(_) => {}
            }
        }
    }
}
