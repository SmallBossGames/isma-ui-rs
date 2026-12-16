//! The ISMA binary exchange format (Kotlin `ru.isma.next.exchange.format`).
//!
//! Layout, everything big-endian (Java `DataInput`/`DataOutput` order):
//! - `u16` column count;
//! - per column: `u16` byte length + UTF-8 name;
//! - rows: `column_count` `f64` values each, row-major.
//!
//! Column layout convention (Kotlin `BinaryEquationIndexProvider` /
//! `BinaryFilePointProvider`): column 0 is TIME; `DE_`-prefixed columns hold
//! the differential-equation values, `AE_`-prefixed columns the algebraic
//! ones, then the `f<i>` right-hand-side columns.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use crate::models::SimulationPoint;

/// Streams rows of `f64` big-endian values (Kotlin `readAllPointsSequence`).
///
/// A clean end of stream — and a truncated partial row — both end the
/// sequence, exactly like the reference's `EOFException` handling.
pub struct RowReader<R> {
    reader: R,
    column_count: usize,
}

impl<R: Read> RowReader<R> {
    pub fn new(reader: R, column_count: usize) -> Self {
        Self {
            reader,
            column_count,
        }
    }

    /// Reads the next row, or `None` at the end of the stream.
    pub fn next_row(&mut self) -> Result<Option<Vec<f64>>, ExchangeError> {
        let mut buf = vec![0u8; self.column_count * 8];
        match self.reader.read_exact(&mut buf) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(error) => return Err(ExchangeError::Io(error)),
        }
        let mut row = Vec::with_capacity(self.column_count);
        for chunk in buf.as_chunks::<8>().0 {
            row.push(f64::from_be_bytes(*chunk));
        }
        Ok(Some(row))
    }
}

/// Maps raw result rows onto [`SimulationPoint`]s using the DE/AE/`f` column
/// convention (Kotlin `BinaryFilePointProvider`).
pub struct PointReader<R> {
    rows: RowReader<R>,
    de_count: usize,
    ae_count: usize,
}

impl PointReader<File> {
    /// Opens a result file for point streaming. The header is skipped (as in
    /// the reference's `readAllPointsSequence`); `column_names` is supplied
    /// separately by the caller.
    pub fn open(path: &Path, column_names: &[String]) -> Result<Self, ExchangeError> {
        let mut file = File::open(path)?;
        skip_header(&mut file)?;
        Self::from_reader(file, column_names)
    }
}

impl<R: Read> PointReader<R> {
    /// Builds a point reader over a stream already positioned past the
    /// header.
    pub(crate) fn from_reader(reader: R, column_names: &[String]) -> Result<Self, ExchangeError> {
        let de_count = column_names
            .iter()
            .filter(|name| name.starts_with("DE_"))
            .count();
        let ae_count = column_names
            .iter()
            .filter(|name| name.starts_with("AE_"))
            .count();
        let column_count = column_names.len();
        Ok(Self {
            rows: RowReader::new(reader, column_count),
            de_count,
            ae_count,
        })
    }

    /// Reads the next point, or `None` at the end of the stream. Rows too
    /// short for the column convention end the stream (the reference would
    /// throw an index error on a corrupt file).
    pub fn next_point(&mut self) -> Result<Option<SimulationPoint>, ExchangeError> {
        let Some(row) = self.rows.next_row()? else {
            return Ok(None);
        };
        let needed = 1 + self.de_count + self.ae_count + self.de_count;
        if row.len() < needed {
            return Ok(None);
        }
        let x = row[0];
        let y_for_de = row[1..1 + self.de_count + self.ae_count].to_vec();
        let rhs_de = row[1 + self.de_count + self.ae_count..needed].to_vec();
        let rhs_ae = row[1 + self.de_count..1 + self.de_count + self.ae_count].to_vec();
        Ok(Some(SimulationPoint {
            x,
            y_for_de,
            rhs_de,
            rhs_ae,
        }))
    }
}

/// Exchange format failures: IO errors, truncation and invalid UTF-8 names.
#[derive(Debug)]
pub enum ExchangeError {
    Io(io::Error),
    InvalidUtf8(std::string::FromUtf8Error),
}

impl From<io::Error> for ExchangeError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<std::string::FromUtf8Error> for ExchangeError {
    fn from(value: std::string::FromUtf8Error) -> Self {
        Self::InvalidUtf8(value)
    }
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "exchange format IO error: {error}"),
            Self::InvalidUtf8(error) => write!(f, "exchange format UTF-8 error: {error}"),
        }
    }
}

impl std::error::Error for ExchangeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::InvalidUtf8(error) => Some(error),
        }
    }
}

/// Consumes the header bytes of a result file without validating them
/// (mirrors the reference's `skipBytes` over the column names).
fn skip_header(reader: &mut impl Read) -> Result<(), ExchangeError> {
    let column_count = read_u16(reader)?;
    for _ in 0..column_count {
        let len = read_u16(reader)?;
        let mut buf = vec![0u8; len as usize];
        reader.read_exact(&mut buf)?;
    }
    Ok(())
}

fn read_u16(reader: &mut impl Read) -> Result<u16, ExchangeError> {
    let mut buf = [0u8; 2];
    reader.read_exact(&mut buf)?;
    Ok(u16::from_be_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn write_read_round_trip() {
        let dir = crate::test_support::temp_dir("exchange-round-trip");
        let path = dir.join("result.bin");
        // Header (TIME, DE_x, AE_y, f0) plus two rows, crafted by hand in
        // the file's big-endian layout.
        let mut bytes = vec![0u8, 4];
        bytes.extend_from_slice(&[0u8, 4]);
        bytes.extend_from_slice(b"TIME");
        bytes.extend_from_slice(&[0u8, 4]);
        bytes.extend_from_slice(b"DE_x");
        bytes.extend_from_slice(&[0u8, 4]);
        bytes.extend_from_slice(b"AE_y");
        bytes.extend_from_slice(&[0u8, 2]);
        bytes.extend_from_slice(b"f0");
        for value in [0.0f64, 1.0, 2.0, 3.0, 1.5, 4.25, 5.5, 6.75] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        std::fs::write(&path, bytes).unwrap();

        let column_names = names(&["TIME", "DE_x", "AE_y", "f0"]);
        let mut reader = PointReader::open(&path, &column_names).unwrap();
        let first = reader.next_point().unwrap().unwrap();
        assert_eq!(first.x, 0.0);
        assert_eq!(first.y_for_de, vec![1.0, 2.0]);
        assert_eq!(first.rhs_de, vec![3.0]);
        assert_eq!(first.rhs_ae, vec![2.0]);
        let second = reader.next_point().unwrap().unwrap();
        assert_eq!(second.x, 1.5);
        assert!(reader.next_point().unwrap().is_none());
    }

    #[test]
    fn truncated_row_ends_the_stream() {
        let dir = crate::test_support::temp_dir("exchange-truncated");
        let path = dir.join("result.bin");
        // One full row (TIME, DE_x, f0), then five bytes of a second row.
        let mut bytes = vec![0u8, 3, 0, 4];
        bytes.extend_from_slice(b"TIME");
        bytes.extend_from_slice(&[0u8, 4]);
        bytes.extend_from_slice(b"DE_x");
        bytes.extend_from_slice(&[0u8, 2]);
        bytes.extend_from_slice(b"f0");
        bytes.extend_from_slice(&0.0f64.to_be_bytes());
        bytes.extend_from_slice(&1.0f64.to_be_bytes());
        bytes.extend_from_slice(&2.0f64.to_be_bytes());
        bytes.extend_from_slice(&[0u8; 5]);
        std::fs::write(&path, bytes).unwrap();

        let column_names = names(&["TIME", "DE_x", "f0"]);
        let mut reader = PointReader::open(&path, &column_names).unwrap();
        assert!(reader.next_point().unwrap().is_some());
        assert!(reader.next_point().unwrap().is_none());
    }
}
