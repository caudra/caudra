//! Query rows as JSON, written into a buffer that never grows past its bound: the first row that
//! does not fit is taken back whole, so no clone of the result outlives the call.

use std::fmt::Write;

use grafeo::Value as Cell;

const NULL: &str = "null";

/// The writer went over its bound.
#[derive(Debug)]
pub(crate) struct Full;

pub(crate) struct Rows {
    out: String,
    limit: usize,
    count: usize,
}

impl Rows {
    /// Rows written into at most `max_bytes`, brackets included.
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            out: String::from("["),
            limit: max_bytes.saturating_sub(1),
            count: 0,
        }
    }

    /// Writes one row, or nothing when it does not fit.
    pub(crate) fn push(&mut self, row: &[Cell]) -> Result<(), Full> {
        let mark = self.out.len();
        let written = self.row(row);
        if written.is_err() {
            self.out.truncate(mark);
        } else {
            self.count += 1;
        }
        written
    }

    pub(crate) fn count(&self) -> usize {
        self.count
    }

    pub(crate) fn finish(mut self) -> String {
        self.out.push(']');
        self.out
    }

    fn row(&mut self, row: &[Cell]) -> Result<(), Full> {
        if self.count > 0 {
            self.put(",")?;
        }
        self.put("[")?;
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                self.put(",")?;
            }
            self.cell(cell)?;
        }
        self.put("]")
    }

    fn put(&mut self, text: &str) -> Result<(), Full> {
        if self.out.len() + text.len() > self.limit {
            return Err(Full);
        }
        self.out.push_str(text);
        Ok(())
    }

    fn cell(&mut self, cell: &Cell) -> Result<(), Full> {
        match cell {
            Cell::Null => self.put(NULL),
            Cell::Bool(flag) => self.put(if *flag { "true" } else { "false" }),
            Cell::Int64(number) => self.put(&number.to_string()),
            Cell::Float64(number) if number.is_finite() => {
                self.put(ryu::Buffer::new().format_finite(*number))
            }
            Cell::String(text) => self.string(text),
            Cell::List(items) => self.list(items.iter()),
            Cell::Vector(items) => {
                self.put("[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        self.put(",")?;
                    }
                    if item.is_finite() {
                        self.put(ryu::Buffer::new().format_finite(*item))?;
                    } else {
                        self.put(NULL)?;
                    }
                }
                self.put("]")
            }
            Cell::Map(entries) => {
                self.put("{")?;
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        self.put(",")?;
                    }
                    self.string(key.as_str())?;
                    self.put(":")?;
                    self.cell(value)?;
                }
                self.put("}")
            }
            Cell::Path { nodes, edges } => {
                self.put("{\"nodes\":")?;
                self.list(nodes.iter())?;
                self.put(",\"edges\":")?;
                self.list(edges.iter())?;
                self.put("}")
            }
            other => self.string(&other.to_string()),
        }
    }

    fn list<'a>(&mut self, items: impl Iterator<Item = &'a Cell>) -> Result<(), Full> {
        self.put("[")?;
        for (index, item) in items.enumerate() {
            if index > 0 {
                self.put(",")?;
            }
            self.cell(item)?;
        }
        self.put("]")
    }

    fn string(&mut self, text: &str) -> Result<(), Full> {
        self.put("\"")?;
        let mut run_start = 0;
        let mut escaped = String::new();
        for (index, byte) in text.bytes().enumerate() {
            let escape = match byte {
                b'"' => "\\\"",
                b'\\' => "\\\\",
                b'\n' => "\\n",
                b'\r' => "\\r",
                b'\t' => "\\t",
                0..0x20 => {
                    escaped.clear();
                    let _ = write!(escaped, "\\u{byte:04x}");
                    escaped.as_str()
                }
                _ => continue,
            };
            self.put(&text[run_start..index])?;
            self.put(escape)?;
            run_start = index + 1;
        }
        self.put(&text[run_start..])?;
        self.put("\"")
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(Cell::String("a\"b\n\u{1}".into()), r#"[["a\"b\n\u0001"]]"# ; "escapes")]
    #[test_case(Cell::Float64(f64::NAN), r#"[["NaN"]]"# ; "non finite float")]
    #[test_case(Cell::List(vec![Cell::Int64(1), Cell::Null].into()), "[[[1,null]]]" ; "list")]
    fn cells_encode_as_json(cell: Cell, expected: &str) {
        let mut rows = Rows::new(usize::MAX);
        rows.push(&[cell]).unwrap();
        assert_eq!(rows.finish(), expected);
    }

    #[test]
    fn a_row_that_does_not_fit_is_taken_back_whole() {
        let mut rows = Rows::new(12);
        rows.push(&[Cell::Int64(1), Cell::Int64(2)]).unwrap();
        assert!(rows.push(&[Cell::String("long".into())]).is_err());
        assert_eq!(rows.count(), 1);
        assert_eq!(rows.finish(), "[[1,2]]");
    }
}
