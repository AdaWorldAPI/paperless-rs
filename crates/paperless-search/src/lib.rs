//! paperless-ngx search on native Tantivy.
//!
//! paperless-ngx searches with `tantivy-py`: it builds a Python
//! `tantivy.Document` per document, copying each field into it (title three
//! times, content three times), and stores every public field, so the index
//! holds a second copy of all text and label names. This crate keeps the
//! same analyzers and fields but:
//!
//! - **feeds Tantivy from Arrow rows** ([`arrow_doc`]): a document is a row
//!   of the record batch Lance returns, and every text value Tantivy sees is a
//!   slice of the Arrow buffer, so indexing copies and serializes nothing;
//! - **stores nothing** ([`index`]): a hit is identified by its `id` fast
//!   column, and a snippet is cut from the text read back from Lance;
//! - **addresses labels through a lance-graph codebook** ([`labels`]): a
//!   document holds label ids, a name is resolved exactly by the
//!   [`LabelBook`] or by text through the [`LabelIndex`].
//!
//! The analyzers ([`analyzers`]) are paperless-ngx's own chains, rebuilt on
//! the AdaWorldAPI Tantivy fork.

pub mod analyzers;
pub mod arrow_doc;
pub mod index;
pub mod labels;

pub use arrow_doc::{ArrowDoc, ArrowRows, BindError, Cell};
pub use index::{DocFields, DocIndex, DocQuery, Hit, LabelIndex, SearchError, Viewer};
pub use labels::{LabelBook, LabelError, LabelId, LabelKind};

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow_array::builder::{ListBuilder, UInt64Builder};
    use arrow_array::{
        ArrayRef, Date32Array, RecordBatch, StringArray, TimestampMicrosecondArray, UInt64Array,
    };
    use tantivy::schema::{Document, TantivyDocument};

    use super::*;

    fn list(rows: &[&[u64]]) -> ArrayRef {
        let mut b = ListBuilder::new(UInt64Builder::new());
        for row in rows {
            if row.is_empty() {
                b.append(false);
            } else {
                for &v in *row {
                    b.values().append_value(v);
                }
                b.append(true);
            }
        }
        Arc::new(b.finish())
    }

    struct Fixture {
        book: LabelBook,
        invoice: LabelId,
        receipt: LabelId,
        acme: LabelId,
        batch: RecordBatch,
    }

    /// Three documents: ACME invoices (owned by user 1, shared with user 2),
    /// a public receipt, and a Japanese invoice shared with group 9.
    fn fixture() -> Fixture {
        let mut book = LabelBook::new();
        let invoice = book.intern(LabelKind::Tag, "Invoice").expect("tag");
        let receipt = book.intern(LabelKind::Tag, "Receipt").expect("tag");
        let acme = book
            .intern(LabelKind::Correspondent, "ACME Rechnungswesen GmbH")
            .expect("corr");
        let micros = 1_700_000_000_000_000_i64;
        let columns: Vec<ArrayRef> = vec![
            Arc::new(UInt64Array::from(vec![10, 11, 12])),
            Arc::new(StringArray::from(vec![
                "ACME invoice March",
                "Bakery receipt",
                "東京の請求書",
            ])),
            Arc::new(StringArray::from(vec![
                Some("Payment for consulting services, invoices attached."),
                Some("Two croissants paid in cash."),
                Some("請求書 東京タワー 2024"),
            ])),
            Arc::new(StringArray::from(vec![
                Some("acme-03.pdf"),
                None,
                Some("tokyo.pdf"),
            ])),
            Arc::new(StringArray::from(vec!["c10", "c11", "c12"])),
            Arc::new(UInt64Array::from(vec![Some(acme.term()), None, None])),
            Arc::new(UInt64Array::from(vec![None::<u64>, None, None])),
            Arc::new(UInt64Array::from(vec![None::<u64>, None, None])),
            list(&[&[invoice.term()], &[receipt.term()], &[invoice.term()]]),
            Arc::new(UInt64Array::from(vec![Some(1), None, Some(3)])),
            Arc::new(UInt64Array::from(vec![Some(2), Some(1), Some(1)])),
            Arc::new(UInt64Array::from(vec![0, 0, 1])),
            Arc::new(Date32Array::from(vec![19_700, 19_701, 19_702])),
            Arc::new(TimestampMicrosecondArray::from(vec![micros; 3]).with_timezone("UTC")),
            Arc::new(TimestampMicrosecondArray::from(vec![micros; 3]).with_timezone("UTC")),
            Arc::new(UInt64Array::from(vec![Some(1), None, Some(5)])),
            list(&[&[2], &[], &[]]),
            list(&[&[], &[], &[9]]),
        ];
        let batch = RecordBatch::try_new(DocIndex::batch_schema(), columns).expect("batch");
        Fixture {
            book,
            invoice,
            receipt,
            acme,
            batch,
        }
    }

    fn ids(hits: &[Hit]) -> Vec<u64> {
        let mut v: Vec<u64> = hits.iter().map(|h| h.id).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn text_label_and_permission_search_over_an_arrow_batch() {
        let f = fixture();
        let mut index = DocIndex::open(None, Some("en")).expect("open");
        assert_eq!(index.index_batch(&f.batch).expect("index"), 3);
        assert_eq!(index.num_docs(), 3);

        // Stemmed full text: "invoices" in the body matches "invoice".
        let q = DocQuery {
            text: Some("invoice"),
            ..DocQuery::default()
        };
        assert_eq!(ids(&index.search(&q, 10).expect("search")), [10]);

        // CJK: the bigram field is not in the default text fields, so this
        // goes through the parser's field syntax.
        let q = DocQuery {
            text: Some("bigram_content:東京"),
            ..DocQuery::default()
        };
        assert_eq!(ids(&index.search(&q, 10).expect("cjk")), [12]);

        // Labels by id: both invoices, then only ACME's.
        let tagged = [(LabelKind::Tag, f.invoice)];
        let q = DocQuery {
            labels: &tagged,
            ..DocQuery::default()
        };
        assert_eq!(ids(&index.search(&q, 10).expect("tag")), [10, 12]);
        let both = [
            (LabelKind::Tag, f.invoice),
            (LabelKind::Correspondent, f.acme),
        ];
        let q = DocQuery {
            labels: &both,
            ..DocQuery::default()
        };
        assert_eq!(ids(&index.search(&q, 10).expect("tag+corr")), [10]);

        // Permissions, paperless-ngx's four rules.
        let visible = |user, groups: &[u64]| {
            let q = DocQuery {
                visible_to: Some(Viewer { user, groups }),
                ..DocQuery::default()
            };
            ids(&index.search(&q, 10).expect("perm"))
        };
        assert_eq!(visible(1, &[]), [10, 11], "owner sees own and public");
        assert_eq!(visible(2, &[]), [10, 11], "shared with user 2");
        assert_eq!(visible(7, &[9]), [11, 12], "shared with group 9");
        assert_eq!(visible(7, &[]), [11], "a stranger sees only public");
    }

    #[test]
    fn label_names_live_in_the_codebook_not_in_documents() {
        let f = fixture();
        let mut index = DocIndex::open(None, Some("en")).expect("open");
        index.index_batch(&f.batch).expect("index");
        // The tag NAME is in no document field ...
        let q = DocQuery {
            text: Some("receipt"),
            ..DocQuery::default()
        };
        assert_eq!(
            ids(&index.search(&q, 10).expect("name")),
            [11],
            "only the title says receipt"
        );
        let q = DocQuery {
            text: Some("rechnungswesen"),
            ..DocQuery::default()
        };
        assert!(index.search(&q, 10).expect("corr name").is_empty());
        // ... it resolves through the codebook (exact) or the label index (text).
        assert_eq!(f.book.lookup(LabelKind::Tag, "Receipt"), Some(f.receipt));
        let mut labels = LabelIndex::new(Some("de")).expect("labels");
        labels
            .rebuild(&f.book.to_batch().expect("label table"))
            .expect("rebuild");
        let found = labels
            .lookup(LabelKind::Correspondent, "rechnungswesen", 5)
            .expect("lookup");
        assert_eq!(found, [f.acme]);
        assert_eq!(f.book.name(found[0]), Some("ACME Rechnungswesen GmbH"));
        // The kind filter holds: no tag is named like that.
        assert!(
            labels
                .lookup(LabelKind::Tag, "rechnungswesen", 5)
                .expect("tag")
                .is_empty()
        );
        // And the resolved id finds the document.
        let corr = [(LabelKind::Correspondent, found[0])];
        let q = DocQuery {
            labels: &corr,
            ..DocQuery::default()
        };
        assert_eq!(ids(&index.search(&q, 10).expect("by id")), [10]);
    }

    #[test]
    fn nothing_is_stored_and_snippets_come_from_the_caller() {
        let f = fixture();
        let mut index = DocIndex::open(None, Some("en")).expect("open");
        index.index_batch(&f.batch).expect("index");
        let reader = index_reader(&index);
        let searcher = reader.searcher();
        let mut values = 0;
        for segment in searcher.segment_readers() {
            let store = segment.get_store_reader(0).expect("store");
            for doc in 0..segment.max_doc() {
                let stored: TantivyDocument = store.get(doc).expect("doc");
                values += stored.iter_fields_and_values().count();
            }
        }
        assert_eq!(values, 0, "the doc store holds no field values");
        let content = "Payment for consulting services, invoices attached.";
        let html = index.snippet("invoice", content).expect("snippet");
        assert!(html.contains("<b>invoices</b>"), "{html}");
    }

    fn index_reader(index: &DocIndex) -> tantivy::IndexReader {
        // The same index, opened as a plain reader for the store check.
        index.reader_for_tests()
    }

    #[test]
    fn autocomplete_reads_words_from_the_content_column() {
        let f = fixture();
        let mut index = DocIndex::open(None, Some("en")).expect("open");
        index.index_batch(&f.batch).expect("index");
        assert_eq!(index.autocomplete("Con", 10).expect("ac"), ["consulting"]);
        assert_eq!(
            index.autocomplete("c", 2).expect("ac"),
            ["cash", "consulting"]
        );
        // Unstemmed: "invoices" stays a whole word here.
        assert_eq!(index.autocomplete("invoic", 10).expect("ac"), ["invoices"]);
        assert!(index.autocomplete("zzz", 10).expect("ac").is_empty());
    }

    #[test]
    fn reindexing_replaces_and_delete_removes() {
        let f = fixture();
        let mut index = DocIndex::open(None, Some("en")).expect("open");
        index.index_batch(&f.batch).expect("index");
        index.index_batch(&f.batch).expect("again");
        assert_eq!(index.num_docs(), 3, "same ids replace, never duplicate");
        index.delete(&[11]).expect("delete");
        assert_eq!(index.num_docs(), 2);
        let q = DocQuery {
            text: Some("croissants"),
            ..DocQuery::default()
        };
        assert!(index.search(&q, 10).expect("gone").is_empty());
    }

    #[test]
    fn an_on_disk_index_reopens_and_a_foreign_one_is_rebuilt() {
        let dir = tempfile::tempdir().expect("dir");
        let f = fixture();
        {
            let mut index = DocIndex::open(Some(dir.path()), Some("en")).expect("open");
            assert!(index.was_rebuilt(), "an empty directory is a fresh build");
            index.index_batch(&f.batch).expect("index");
        }
        let index = DocIndex::open(Some(dir.path()), Some("en")).expect("reopen");
        assert!(!index.was_rebuilt());
        assert_eq!(index.num_docs(), 3);
        drop(index);

        let other = tempfile::tempdir().expect("dir");
        let mut b = tantivy::schema::Schema::builder();
        b.add_text_field("unrelated", tantivy::schema::TEXT);
        tantivy::Index::create_in_dir(other.path(), b.build()).expect("foreign index");
        let index = DocIndex::open(Some(other.path()), None).expect("open foreign");
        assert!(
            index.was_rebuilt(),
            "another schema is discarded, not migrated"
        );
        assert_eq!(index.num_docs(), 0);
    }

    #[test]
    fn a_batch_without_a_required_column_is_refused() {
        let f = fixture();
        let without_tags = f
            .batch
            .project(&[0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 17])
            .expect("project");
        let mut index = DocIndex::open(None, None).expect("open");
        let err = index.index_batch(&without_tags).expect_err("tags missing");
        assert!(
            matches!(err, SearchError::Bind(BindError::MissingColumn(ref c)) if c == "tags"),
            "{err}"
        );
        assert_eq!(index.num_docs(), 0);
    }
}
