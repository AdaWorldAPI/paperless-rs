//! Labels (correspondents, document types, storage paths, tags) as codebook
//! entries.
//!
//! paperless-ngx writes each label's NAME into every document it indexes
//! (`correspondent`, `document_type`, `storage_path`, `tag` and their bigram
//! twins), so renaming a tag means reindexing every document that carries
//! it. Here a document carries only the label's [`LabelId`]; the name lives
//! once, in a lance-graph [`Codebook`](lance_graph_contract::codebook::Codebook).
//!
//! A label is looked up two ways:
//!
//! - **exactly**, by name, through the codebook ([`LabelBook::lookup`]);
//! - **by text** (stemmed words, prefixes, CJK bigrams) through the label
//!   index ([`crate::LabelIndex`]), which is fed from [`LabelBook::to_batch`].
//!
//! Each codebook holds at most 255 labels, addressed by a 1-byte index; a
//! kind that fills its codebook continues in a newly minted family, which is
//! the codebook's own split rule. A [`LabelId`] is therefore
//! `(family, index)`, and its index term is `family << 8 | index`.

use std::sync::Arc;

use arrow_array::{ArrayRef, RecordBatch, StringArray, UInt8Array, UInt16Array};
use arrow_schema::{ArrowError, DataType, Field, Schema};
use lance_graph_contract::codebook::FamilyCodebookRegistry;

/// The four label kinds paperless-ngx attaches to a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LabelKind {
    /// `Correspondent` (one per document).
    Correspondent,
    /// `DocumentType` (one per document).
    DocumentType,
    /// `StoragePath` (one per document).
    StoragePath,
    /// `Tag` (any number per document).
    Tag,
}

impl LabelKind {
    /// Every kind, in a fixed order.
    pub const ALL: [Self; 4] = [
        Self::Correspondent,
        Self::DocumentType,
        Self::StoragePath,
        Self::Tag,
    ];

    /// The stable code stored in the label table.
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Correspondent => 1,
            Self::DocumentType => 2,
            Self::StoragePath => 3,
            Self::Tag => 4,
        }
    }

    /// The kind for a stored code.
    #[must_use]
    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }

    fn slot(self) -> usize {
        usize::from(self.code() - 1)
    }
}

/// A label's address: the codebook family and the 1-byte index within it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LabelId {
    /// The codebook family.
    pub family: u16,
    /// The 1-based index in that family's codebook.
    pub index: u8,
}

impl LabelId {
    /// The value indexed for this label in a document's label field.
    #[must_use]
    pub fn term(self) -> u64 {
        (u64::from(self.family) << 8) | u64::from(self.index)
    }

    /// The label for an indexed value, or `None` for index 0 (the codebook's
    /// reserved empty slot) or a value wider than a family and an index.
    #[must_use]
    pub fn from_term(term: u64) -> Option<Self> {
        let index = u8::try_from(term & 0xFF).ok()?;
        let family = u16::try_from(term >> 8).ok()?;
        (index != 0).then_some(Self { family, index })
    }
}

/// Why a label could not be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelError {
    /// Every family id is in use.
    FamiliesExhausted,
    /// A row of a label table is malformed.
    BadRow(String),
}

/// All labels of an archive: one chain of codebook families per kind.
#[derive(Debug, Clone, Default)]
pub struct LabelBook {
    registry: FamilyCodebookRegistry,
    chains: [Vec<u16>; 4],
    next_family: u16,
}

impl LabelBook {
    /// An empty book. Family 0 is never minted, so a zero term never names a
    /// label.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_family: 1,
            ..Self::default()
        }
    }

    fn mint(&mut self, kind: LabelKind) -> Result<u16, LabelError> {
        let family = self.next_family;
        self.next_family = family.checked_add(1).ok_or(LabelError::FamiliesExhausted)?;
        self.chains[kind.slot()].push(family);
        self.registry.entry(family);
        Ok(family)
    }

    /// The id of `name` under `kind`, adding it if new. A full codebook
    /// continues in a newly minted family.
    ///
    /// # Errors
    /// [`LabelError::FamiliesExhausted`] when no family id is left.
    pub fn intern(&mut self, kind: LabelKind, name: &str) -> Result<LabelId, LabelError> {
        if let Some(id) = self.lookup(kind, name) {
            return Ok(id);
        }
        let family = match self.chains[kind.slot()].last() {
            Some(&f) => f,
            None => self.mint(kind)?,
        };
        if let Some(index) = self.registry.intern(family, name) {
            return Ok(LabelId { family, index });
        }
        let family = self.mint(kind)?;
        let index = self
            .registry
            .intern(family, name)
            .ok_or(LabelError::FamiliesExhausted)?;
        Ok(LabelId { family, index })
    }

    /// The id of `name` under `kind`, exact match, if present.
    #[must_use]
    pub fn lookup(&self, kind: LabelKind, name: &str) -> Option<LabelId> {
        self.chains[kind.slot()].iter().find_map(|&family| {
            let index = self.registry.get(family)?.index_of(name)?;
            Some(LabelId { family, index })
        })
    }

    /// The name of a label, if present.
    #[must_use]
    pub fn name(&self, id: LabelId) -> Option<&str> {
        self.registry.resolve(id.family, id.index)
    }

    /// The kind a label's family belongs to.
    #[must_use]
    pub fn kind_of(&self, id: LabelId) -> Option<LabelKind> {
        LabelKind::ALL
            .into_iter()
            .find(|k| self.chains[k.slot()].contains(&id.family))
    }

    /// Every label of `kind`, in family then index order.
    pub fn labels(&self, kind: LabelKind) -> impl Iterator<Item = (LabelId, &str)> + '_ {
        self.chains[kind.slot()].iter().flat_map(move |&family| {
            let book = self.registry.get(family);
            (1..=u8::MAX).map_while(move |index| {
                let name = book?.label(index)?;
                Some((LabelId { family, index }, name))
            })
        })
    }

    /// The Arrow schema of a label table: `kind`, `family`, `index`, `name`.
    #[must_use]
    pub fn schema() -> Arc<Schema> {
        Arc::new(Schema::new(vec![
            Field::new("kind", DataType::UInt8, false),
            Field::new("family", DataType::UInt16, false),
            Field::new("index", DataType::UInt8, false),
            Field::new("name", DataType::Utf8, false),
        ]))
    }

    /// The book as one record batch: the shape of a Lance label table, and
    /// the input of [`crate::LabelIndex::rebuild`].
    ///
    /// # Errors
    /// An Arrow error if the columns do not fit the schema (they always do).
    pub fn to_batch(&self) -> Result<RecordBatch, ArrowError> {
        let mut kind = Vec::new();
        let mut family = Vec::new();
        let mut index = Vec::new();
        let mut name = Vec::new();
        for k in LabelKind::ALL {
            for (id, n) in self.labels(k) {
                kind.push(k.code());
                family.push(id.family);
                index.push(id.index);
                name.push(n);
            }
        }
        let columns: Vec<ArrayRef> = vec![
            Arc::new(UInt8Array::from(kind)),
            Arc::new(UInt16Array::from(family)),
            Arc::new(UInt8Array::from(index)),
            Arc::new(StringArray::from(name)),
        ];
        RecordBatch::try_new(Self::schema(), columns)
    }

    /// Rebuild a book from label-table batches, keeping every family and
    /// index as stored. Rows must arrive in family then index order, as
    /// [`Self::to_batch`] writes them, because a codebook assigns indexes in
    /// insertion order.
    ///
    /// # Errors
    /// [`LabelError::BadRow`] when a column is missing or mistyped, a kind
    /// code is unknown, a family changes kind, or an index does not land
    /// where it was stored.
    pub fn from_batches<'a>(
        batches: impl IntoIterator<Item = &'a RecordBatch>,
    ) -> Result<Self, LabelError> {
        let mut book = Self::new();
        for batch in batches {
            let col = |name: &str| {
                batch
                    .column_by_name(name)
                    .ok_or_else(|| LabelError::BadRow(format!("missing column {name}")))
            };
            let bad = |what: &str| LabelError::BadRow(format!("column {what} has the wrong type"));
            let kinds = col("kind")?
                .as_any()
                .downcast_ref::<UInt8Array>()
                .ok_or_else(|| bad("kind"))?;
            let families = col("family")?
                .as_any()
                .downcast_ref::<UInt16Array>()
                .ok_or_else(|| bad("family"))?;
            let indexes = col("index")?
                .as_any()
                .downcast_ref::<UInt8Array>()
                .ok_or_else(|| bad("index"))?;
            let names = col("name")?
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| bad("name"))?;
            for row in 0..batch.num_rows() {
                let kind = LabelKind::from_code(kinds.value(row))
                    .ok_or_else(|| LabelError::BadRow(format!("row {row}: unknown kind")))?;
                let family = families.value(row);
                let stored = indexes.value(row);
                match book.kind_of(LabelId { family, index: 1 }) {
                    Some(k) if k != kind => {
                        return Err(LabelError::BadRow(format!(
                            "row {row}: family {family} belongs to another kind"
                        )));
                    }
                    Some(_) => {}
                    None => {
                        book.chains[kind.slot()].push(family);
                        book.registry.entry(family);
                        book.next_family = book.next_family.max(family.saturating_add(1));
                    }
                }
                let got = book.registry.intern(family, names.value(row));
                if got != Some(stored) {
                    return Err(LabelError::BadRow(format!(
                        "row {row}: stored index {stored} landed at {got:?}"
                    )));
                }
            }
        }
        Ok(book)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_resolves_both_ways_and_kinds_do_not_mix() {
        let mut book = LabelBook::new();
        let invoice = book.intern(LabelKind::Tag, "invoice").expect("tag");
        let acme = book
            .intern(LabelKind::Correspondent, "invoice")
            .expect("correspondent");
        assert_ne!(invoice, acme, "same name, different kind, different id");
        assert_eq!(book.lookup(LabelKind::Tag, "invoice"), Some(invoice));
        assert_eq!(book.name(invoice), Some("invoice"));
        assert_eq!(book.kind_of(acme), Some(LabelKind::Correspondent));
        assert_eq!(
            book.intern(LabelKind::Tag, "invoice"),
            Ok(invoice),
            "intern is idempotent"
        );
        assert_eq!(book.lookup(LabelKind::DocumentType, "invoice"), None);
    }

    #[test]
    fn a_full_codebook_continues_in_a_new_family() {
        let mut book = LabelBook::new();
        let ids: Vec<LabelId> = (0..300)
            .map(|i| {
                book.intern(LabelKind::Tag, &format!("tag-{i}"))
                    .expect("intern")
            })
            .collect();
        let families: std::collections::BTreeSet<u16> = ids.iter().map(|id| id.family).collect();
        assert_eq!(families.len(), 2, "255 + 45 labels need two families");
        assert_eq!(ids[254].index, 255);
        assert_eq!(ids[255].index, 1);
        assert_eq!(book.lookup(LabelKind::Tag, "tag-299"), Some(ids[299]));
        assert_eq!(book.labels(LabelKind::Tag).count(), 300);
    }

    #[test]
    fn terms_round_trip_and_zero_names_nothing() {
        let id = LabelId {
            family: 513,
            index: 7,
        };
        assert_eq!(LabelId::from_term(id.term()), Some(id));
        assert_eq!(LabelId::from_term(0), None);
        assert_eq!(
            LabelId::from_term(1 << 8),
            None,
            "index 0 is the empty slot"
        );
        assert_eq!(
            LabelId::from_term(u64::MAX),
            None,
            "wider than family + index"
        );
    }

    #[test]
    fn the_label_table_round_trips_every_id() {
        let mut book = LabelBook::new();
        for i in 0..260 {
            book.intern(LabelKind::Tag, &format!("t{i}")).expect("tag");
        }
        book.intern(LabelKind::Correspondent, "ACME GmbH")
            .expect("corr");
        book.intern(LabelKind::DocumentType, "請求書")
            .expect("type");
        let batch = book.to_batch().expect("batch");
        assert_eq!(batch.num_rows(), 262);
        let back = LabelBook::from_batches([&batch]).expect("reload");
        for kind in LabelKind::ALL {
            let a: Vec<_> = book.labels(kind).collect();
            let b: Vec<_> = back.labels(kind).collect();
            assert_eq!(a, b, "{kind:?}");
        }
        // New labels after a reload do not reuse a stored family.
        let mut back = back;
        let fresh = back
            .intern(LabelKind::StoragePath, "archive/2024")
            .expect("path");
        assert!(
            book.kind_of(LabelId {
                family: fresh.family,
                index: 1
            })
            .is_none()
        );
    }

    #[test]
    fn a_reload_refuses_rows_out_of_order() {
        let mut book = LabelBook::new();
        book.intern(LabelKind::Tag, "a").expect("a");
        book.intern(LabelKind::Tag, "b").expect("b");
        let batch = book.to_batch().expect("batch");
        let reversed = batch.slice(1, 1);
        let err = LabelBook::from_batches([&reversed]).expect_err("index 2 cannot land first");
        assert!(matches!(err, LabelError::BadRow(_)));
    }
}
