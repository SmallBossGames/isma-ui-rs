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
    io::{self, Read, Write},
    path::Path,
};

use crate::models::{SimulationMetadata, SimulationPoint};

/// Reads the column-name header of a result file (Kotlin `readMetadata`).
pub fn read_metadata(path: &Path) -> Result<SimulationMetadata, ExchangeError> {
    let file = File::open(path)?;
    let mut reader = HeaderReader::new(file);
    let column_names = reader.read_names()?;
    Ok(SimulationMetadata { column_names })
}

/// Writes header + rows in one pass (Kotlin `writeAll`).
pub fn write_all(
    path: &Path,
    column_names: &[String],
    points: impl IntoIterator<Item = Vec<f64>>,
) -> Result<(), ExchangeError> {
    let file = File::create(path)?;
    let mut writer = RowWriter::new(file);
    writer.write_header(column_names)?;
    for point in points {
        writer.write_row(&point)?;
    }
    writer.finish()?;
    Ok(())
}

/// Streams the header of a result file: `u16` count, then per column a `u16`
/// length and UTF-8 name bytes.
pub struct HeaderReader<R> {
    reader: R,
}

impl<R: Read> HeaderReader<R> {
    pub fn new(reader: R) -> Self {
        Self { reader }
    }

    /// Reads the column names. Truncated input is an error.
    pub fn read_names(&mut self) -> Result<Vec<String>, ExchangeError> {
        let column_count = read_u16(&mut self.reader)?;
        let mut names = Vec::with_capacity(column_count as usize);
        for _ in 0..column_count {
            let len = read_u16(&mut self.reader)?;
            let mut buf = vec![0u8; len as usize];
            self.reader.read_exact(&mut buf)?;
            names.push(String::from_utf8(buf)?);
        }
        Ok(names)
    }
}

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
    /// separately, typically from [`read_metadata`].
    pub fn open(path: &Path, column_names: &[String]) -> Result<Self, ExchangeError> {
        let mut file = File::open(path)?;
        skip_header(&mut file)?;
        Self::from_reader(file, column_names)
    }
}

impl<R: Read> PointReader<R> {
    /// Builds a point reader over a stream already positioned past the
    /// header.
    pub fn from_reader(reader: R, column_names: &[String]) -> Result<Self, ExchangeError> {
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

/// Appends rows to a file opened for writing (Kotlin `writePoints`); kept
/// separate from [`write_all`] for parity with the reference's two-phase API.
pub struct RowWriter<W> {
    writer: W,
}

impl<W: Write> RowWriter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }

    /// Writes the column-name header.
    pub fn write_header(&mut self, column_names: &[String]) -> Result<(), ExchangeError> {
        write_u16(&mut self.writer, column_names.len())?;
        for name in column_names {
            let bytes = name.as_bytes();
            write_u16(&mut self.writer, bytes.len())?;
            self.writer.write_all(bytes)?;
        }
        Ok(())
    }

    /// Writes one row of values.
    pub fn write_row(&mut self, row: &[f64]) -> Result<(), ExchangeError> {
        for value in row {
            self.writer.write_all(&value.to_be_bytes())?;
        }
        Ok(())
    }

    /// Flushes and closes the underlying writer.
    pub fn finish(mut self) -> Result<(), ExchangeError> {
        self.writer.flush()?;
        Ok(())
    }
}

/// DE/AE column counts inferred from the column-name prefixes (Kotlin
/// `BinaryEquationIndexProvider`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnLayout {
    pub de_count: usize,
    pub ae_count: usize,
}

impl ColumnLayout {
    pub fn from_column_names(names: &[String]) -> Self {
        let first_ae = names.iter().position(|name| name.starts_with("AE_"));
        let first_f = names.iter().position(|name| name.starts_with('f'));

        let de_count = match (first_ae, first_f) {
            (Some(ae), _) if ae > 0 => ae - 1,
            (_, Some(f)) if f > 0 => f - 1,
            _ => names.len().saturating_sub(1),
        };
        // The reference subtracts blindly and would underflow on a column
        // order where `f` precedes `AE_`; such files are not producible.
        let ae_count = match (first_ae, first_f) {
            (Some(ae), Some(f)) if ae > 0 && f > ae => f - ae,
            _ => 0,
        };

        Self { de_count, ae_count }
    }

    /// The column name of the `index`-th differential equation (Kotlin
    /// `getDifferentialEquationCode`).
    pub fn de_code<'a>(&self, names: &'a [String], index: usize) -> Option<&'a str> {
        names.get(1 + index).map(String::as_str)
    }

    /// The column name of the `index`-th algebraic equation (Kotlin
    /// `getAlgebraicEquationCode`).
    pub fn ae_code<'a>(&self, names: &'a [String], index: usize) -> Option<&'a str> {
        names.get(1 + self.de_count + index).map(String::as_str)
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

fn write_u16(writer: &mut impl Write, value: usize) -> Result<(), ExchangeError> {
    let value = u16::try_from(value).map_err(|_| {
        ExchangeError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "exchange format value exceeds u16",
        ))
    })?;
    writer.write_all(&value.to_be_bytes())?;
    Ok(())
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
        let column_names = names(&["TIME", "DE_x", "AE_y", "f0"]);
        let points: Vec<Vec<f64>> = vec![vec![0.0, 1.0, 2.0, 3.0], vec![1.5, 4.25, 5.5, 6.75]];
        write_all(&path, &column_names, points.iter().cloned()).unwrap();

        let metadata = read_metadata(&path).unwrap();
        assert_eq!(metadata.column_names, column_names);

        let mut reader = PointReader::open(&path, &metadata.column_names).unwrap();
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

    #[test]
    fn column_layout_inference() {
        // DE columns first, then AE, then f columns.
        let layout =
            ColumnLayout::from_column_names(&names(&["TIME", "DE_x", "DE_y", "AE_a", "f0"]));
        assert_eq!(
            layout,
            ColumnLayout {
                de_count: 2,
                ae_count: 1
            }
        );
        assert_eq!(
            layout.de_code(&names(&["TIME", "DE_x", "DE_y", "AE_a", "f0"]), 1),
            Some("DE_y")
        );
        assert_eq!(
            layout.ae_code(&names(&["TIME", "DE_x", "DE_y", "AE_a", "f0"]), 0),
            Some("AE_a")
        );

        // No AE columns: de up to the first f column.
        let layout = ColumnLayout::from_column_names(&names(&["TIME", "DE_x", "f0"]));
        assert_eq!(
            layout,
            ColumnLayout {
                de_count: 1,
                ae_count: 0
            }
        );

        // Only f columns.
        let layout = ColumnLayout::from_column_names(&names(&["TIME", "f0", "f1"]));
        assert_eq!(
            layout,
            ColumnLayout {
                de_count: 0,
                ae_count: 0
            }
        );

        // TIME only.
        let layout = ColumnLayout::from_column_names(&names(&["TIME"]));
        assert_eq!(
            layout,
            ColumnLayout {
                de_count: 0,
                ae_count: 0
            }
        );
    }
}
