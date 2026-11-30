//! A Tantivy document that is one row of an Arrow record batch.
//!
//! Lance returns record batches; their string columns are offset + byte
//! buffers behind `Arc`s. [`ArrowRows`] binds columns of one batch to index
//! fields once, and each [`ArrowDoc`] is that binding plus a row number. When
//! Tantivy walks a document's values it receives `&str` slices that point
//! into the Arrow buffer, so indexing copies no text: there is no `String` per
//! field, no `TantivyDocument`, and nothing serialized. The fork's segment
//! writer indexes any `Document` generically ("zero-copy for any `Document`
//! type", `src/indexer/segment_writer.rs`).
//!
//! One column may feed several fields; `title` feeds `title`, `title_sort`,
//! `simple_title` and `bigram_title`, each with its own analyzer, from the
//! same slice. A list column (a document's tags, its viewers) yields one
//! value per element. A null cell yields nothing.

use std::iter::Empty;
use std::sync::Arc;

use arrow_array::cast::AsArray;
use arrow_array::types::UInt64Type;
use arrow_array::{
    Array, Date32Array, LargeStringArray, ListArray, RecordBatch, StringArray,
    TimestampMicrosecondArray, UInt64Array,
};
use arrow_schema::{DataType, TimeUnit};
use tantivy::DateTime;
use tantivy::schema::document::{ReferenceValue, ReferenceValueLeaf};
use tantivy::schema::{Document, Field, Value};

/// One indexed value, borrowed from the batch.
#[derive(Debug, Clone)]
pub enum Cell<'a> {
    /// A string slice inside an Arrow buffer.
    Str(&'a str),
    /// An unsigned integer.
    U64(u64),
    /// A timestamp.
    Date(DateTime),
}

impl<'a> Value<'a> for Cell<'a> {
    type ArrayIter = Empty<Self>;
    type ObjectIter = Empty<(&'a str, Self)>;

    fn as_value(&self) -> ReferenceValue<'a, Self> {
        ReferenceValue::Leaf(match self {
            Self::Str(s) => ReferenceValueLeaf::Str(s),
            Self::U64(v) => ReferenceValueLeaf::U64(*v),
            Self::Date(d) => ReferenceValueLeaf::Date(*d),
        })
    }
}

/// A typed column, downcast once per batch.
#[derive(Debug, Clone)]
enum Column {
    Utf8(StringArray),
    LargeUtf8(LargeStringArray),
    U64(UInt64Array),
    U64List(ListArray),
    TimestampMicros(TimestampMicrosecondArray),
    Date32(Date32Array),
}

impl Column {
    fn of(array: &dyn Array) -> Result<Self, BindError> {
        Ok(match array.data_type() {
            DataType::Utf8 => Self::Utf8(array.as_string::<i32>().clone()),
            DataType::LargeUtf8 => Self::LargeUtf8(array.as_string::<i64>().clone()),
            DataType::UInt64 => Self::U64(array.as_primitive::<UInt64Type>().clone()),
            DataType::List(item) if item.data_type() == &DataType::UInt64 => {
                Self::U64List(array.as_list::<i32>().clone())
            }
            DataType::Timestamp(TimeUnit::Microsecond, _) => {
                Self::TimestampMicros(array.as_primitive().clone())
            }
            DataType::Date32 => Self::Date32(array.as_primitive().clone()),
            other => return Err(BindError::Unsupported(other.clone())),
        })
    }

    /// The number of values this column yields at `row`.
    fn len_at(&self, row: usize) -> usize {
        let null = |a: &dyn Array| a.is_null(row);
        match self {
            Self::Utf8(a) => usize::from(!null(a)),
            Self::LargeUtf8(a) => usize::from(!null(a)),
            Self::U64(a) => usize::from(!null(a)),
            Self::TimestampMicros(a) => usize::from(!null(a)),
            Self::Date32(a) => usize::from(!null(a)),
            Self::U64List(a) => {
                if null(a) {
                    0
                } else {
                    let offsets = a.value_offsets();
                    (offsets[row + 1] - offsets[row]) as usize
                }
            }
        }
    }

    /// The `k`-th value at `row`; `k < len_at(row)`.
    fn value_at(&self, row: usize, k: usize) -> Cell<'_> {
        match self {
            Self::Utf8(a) => Cell::Str(a.value(row)),
            Self::LargeUtf8(a) => Cell::Str(a.value(row)),
            Self::U64(a) => Cell::U64(a.value(row)),
            Self::TimestampMicros(a) => Cell::Date(DateTime::from_timestamp_micros(a.value(row))),
            Self::Date32(a) => Cell::Date(DateTime::from_timestamp_secs(
                i64::from(a.value(row)) * 86_400,
            )),
            Self::U64List(a) => {
                let start = a.value_offsets()[row] as usize;
                let values = a.values().as_primitive::<UInt64Type>();
                Cell::U64(values.value(start + k))
            }
        }
    }
}

/// Why a batch could not be bound to index fields.
#[derive(Debug, Clone, PartialEq)]
pub enum BindError {
    /// The batch has no column of this name.
    MissingColumn(String),
    /// The column's Arrow type is not one this module reads.
    Unsupported(DataType),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingColumn(c) => write!(f, "record batch has no column {c:?}"),
            Self::Unsupported(t) => write!(f, "column type {t} is not indexed"),
        }
    }
}

impl std::error::Error for BindError {}

/// One record batch with its columns bound to index fields.
#[derive(Debug)]
pub struct ArrowRows {
    bindings: Vec<(Field, Column)>,
    rows: usize,
}

impl ArrowRows {
    /// Bind `batch`'s columns to fields. Each `(column name, field)` pair is
    /// one binding; a column may appear in several pairs. A column the batch
    /// lacks is an error, never a silently empty field.
    ///
    /// # Errors
    /// [`BindError`] for a missing column or an unsupported Arrow type.
    pub fn bind(batch: &RecordBatch, fields: &[(&str, Field)]) -> Result<Arc<Self>, BindError> {
        let mut bindings = Vec::with_capacity(fields.len());
        for &(name, field) in fields {
            let array = batch
                .column_by_name(name)
                .ok_or_else(|| BindError::MissingColumn(name.to_string()))?;
            bindings.push((field, Column::of(array.as_ref())?));
        }
        Ok(Arc::new(Self {
            bindings,
            rows: batch.num_rows(),
        }))
    }

    /// The number of rows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows
    }

    /// Whether the batch has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    /// Every row as a document.
    pub fn docs(self: &Arc<Self>) -> impl Iterator<Item = ArrowDoc> + '_ {
        (0..self.rows).map(move |row| ArrowDoc {
            rows: Arc::clone(self),
            row,
        })
    }
}

/// One row of an [`ArrowRows`] batch, as a Tantivy document.
#[derive(Debug, Clone)]
pub struct ArrowDoc {
    rows: Arc<ArrowRows>,
    row: usize,
}

impl ArrowDoc {
    /// The row number in its batch.
    #[must_use]
    pub fn row(&self) -> usize {
        self.row
    }
}

/// Walks the bindings of one row, and the elements of a list cell.
pub struct CellIter<'a> {
    doc: &'a ArrowDoc,
    binding: usize,
    element: usize,
}

impl<'a> Iterator for CellIter<'a> {
    type Item = (Field, Cell<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        let bindings = &self.doc.rows.bindings;
        while let Some((field, column)) = bindings.get(self.binding) {
            if self.element < column.len_at(self.doc.row) {
                let cell = column.value_at(self.doc.row, self.element);
                self.element += 1;
                return Some((*field, cell));
            }
            self.binding += 1;
            self.element = 0;
        }
        None
    }
}

impl Document for ArrowDoc {
    type Value<'a> = Cell<'a>;
    type FieldsValuesIter<'a> = CellIter<'a>;

    fn iter_fields_and_values(&self) -> CellIter<'_> {
        CellIter {
            doc: self,
            binding: 0,
            element: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::ArrayRef;
    use arrow_array::builder::{ListBuilder, UInt64Builder};
    use arrow_schema::{Field as ArrowField, Schema};
    use tantivy::schema::{FAST, INDEXED, Schema as TantivySchema, TEXT};

    use super::*;

    fn batch() -> RecordBatch {
        let mut tags = ListBuilder::new(UInt64Builder::new());
        tags.values().append_value(7);
        tags.values().append_value(9);
        tags.append(true);
        tags.append(false);
        let tags = tags.finish();
        let columns: Vec<ArrayRef> = vec![
            Arc::new(UInt64Array::from(vec![1, 2])),
            Arc::new(StringArray::from(vec![Some("Invoice ACME"), None])),
            Arc::new(tags),
        ];
        let schema = Schema::new(vec![
            ArrowField::new("id", DataType::UInt64, false),
            ArrowField::new("title", DataType::Utf8, true),
            ArrowField::new("tags", columns[2].data_type().clone(), true),
        ]);
        RecordBatch::try_new(Arc::new(schema), columns).expect("batch")
    }

    #[test]
    fn values_are_slices_of_the_arrow_buffer() {
        let b = batch();
        let mut s = TantivySchema::builder();
        let id = s.add_u64_field("id", INDEXED | FAST);
        let title = s.add_text_field("title", TEXT);
        let title_again = s.add_text_field("title_again", TEXT);
        let tag = s.add_u64_field("tag", INDEXED | FAST);
        let rows = ArrowRows::bind(
            &b,
            &[
                ("id", id),
                ("title", title),
                ("title", title_again),
                ("tags", tag),
            ],
        )
        .expect("bind");
        let docs: Vec<ArrowDoc> = rows.docs().collect();
        let first: Vec<(Field, Cell<'_>)> = docs[0].iter_fields_and_values().collect();
        assert_eq!(first.len(), 5, "id, title twice, two tags");
        let buffer = b.column(1).as_string::<i32>().value(0);
        for (field, cell) in &first {
            if *field == title || *field == title_again {
                let Cell::Str(s) = cell else {
                    panic!("text expected")
                };
                assert!(
                    std::ptr::eq(s.as_ptr(), buffer.as_ptr()),
                    "borrowed, not copied"
                );
            }
        }
        let tags: Vec<u64> = first
            .iter()
            .filter(|(f, _)| *f == tag)
            .map(|(_, c)| c.as_u64().expect("u64"))
            .collect();
        assert_eq!(tags, [7, 9]);
        // Row 1: null title and null tag list yield nothing but the id.
        let second: Vec<_> = docs[1].iter_fields_and_values().collect();
        assert_eq!(second.len(), 1);
    }

    #[test]
    fn a_missing_or_unsupported_column_is_an_error() {
        let b = batch();
        let mut s = TantivySchema::builder();
        let f = s.add_text_field("x", TEXT);
        assert_eq!(
            ArrowRows::bind(&b, &[("nope", f)]).expect_err("missing"),
            BindError::MissingColumn("nope".to_string())
        );
        let floats = RecordBatch::try_new(
            Arc::new(Schema::new(vec![ArrowField::new(
                "f",
                DataType::Float64,
                false,
            )])),
            vec![Arc::new(arrow_array::Float64Array::from(vec![1.0])) as ArrayRef],
        )
        .expect("batch");
        assert_eq!(
            ArrowRows::bind(&floats, &[("f", f)]).expect_err("float"),
            BindError::Unsupported(DataType::Float64)
        );
    }
}
