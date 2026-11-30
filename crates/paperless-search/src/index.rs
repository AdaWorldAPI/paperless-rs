//! The document index and the label index.
//!
//! **Document index.** The field list follows paperless-ngx
//! `_schema.py::field_descriptors()` with three differences, each on purpose:
//!
//! 1. **Nothing is stored.** paperless-ngx stores every public field, so the
//!    index carries a second copy of each title, body and label name. Here a
//!    hit is identified by the `id` fast column, the text stays in Lance, and
//!    a snippet is generated from the text the caller reads back
//!    ([`DocIndex::snippet`]).
//! 2. **Labels are ids.** `correspondent`, `document_type`, `storage_path` and
//!    `tag` hold [`LabelId::term`] values, not names, and the bigram and sort
//!    fields over label names are gone. A name is resolved through the
//!    [`crate::LabelBook`] (exact) or the [`LabelIndex`] (by text), so renaming
//!    a label never touches a document.
//! 3. **Autocomplete reads the content column.** paperless-ngx extracts
//!    words in Python and adds each as its own value; here the content column
//!    is indexed a second time with the same simple → lowercase → ascii_fold
//!    chain, which yields the same terms.
//!
//! Not built yet: the `notes` and `custom_fields` JSON fields, the
//! `correspondent_sort` / `type_sort` fields (sorting by label name), and
//! paperless-ngx's query language (`_query.py`); [`DocQuery::text`] uses
//! Tantivy's own query parser until that lands.
//!
//! Documents arrive as Arrow record batches with the columns of
//! [`DocIndex::batch_schema`]; see [`crate::arrow_doc`] for why that copies
//! no text.

use std::path::Path;
use std::sync::Arc;

use arrow_array::{ArrayRef, RecordBatch, UInt8Array, UInt16Array, UInt64Array};
use arrow_schema::{DataType, Field as ArrowField, Schema as ArrowSchema, TimeUnit};
use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::query::{AllQuery, BooleanQuery, ExistsQuery, Occur, Query, QueryParser, TermQuery};
use tantivy::schema::{
    DateOptions, Field, IndexRecordOption, NumericOptions, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, Term};

use crate::analyzers;
use crate::arrow_doc::{ArrowDoc, ArrowRows, BindError};
use crate::labels::{LabelId, LabelKind};

/// Writer heap per index, in bytes.
const WRITER_HEAP: usize = 50_000_000;

/// Why an index operation failed.
#[derive(Debug)]
pub enum SearchError {
    /// Tantivy failed.
    Tantivy(tantivy::TantivyError),
    /// The query text did not parse.
    Query(String),
    /// A record batch does not have the expected columns.
    Bind(BindError),
    /// The index directory could not be prepared.
    Io(std::io::Error),
    /// An Arrow batch could not be assembled.
    Arrow(arrow_schema::ArrowError),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tantivy(e) => write!(f, "tantivy: {e}"),
            Self::Query(e) => write!(f, "query: {e}"),
            Self::Bind(e) => write!(f, "batch: {e}"),
            Self::Io(e) => write!(f, "index directory: {e}"),
            Self::Arrow(e) => write!(f, "arrow: {e}"),
        }
    }
}

impl std::error::Error for SearchError {}

impl From<tantivy::TantivyError> for SearchError {
    fn from(e: tantivy::TantivyError) -> Self {
        Self::Tantivy(e)
    }
}

impl From<BindError> for SearchError {
    fn from(e: BindError) -> Self {
        Self::Bind(e)
    }
}

impl From<std::io::Error> for SearchError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<arrow_schema::ArrowError> for SearchError {
    fn from(e: arrow_schema::ArrowError) -> Self {
        Self::Arrow(e)
    }
}

/// Indexed, not stored, with positions, under `analyzer`.
fn text(analyzer: &str) -> TextOptions {
    TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(analyzer)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    )
}

/// Indexed and fast, not stored.
fn number() -> NumericOptions {
    NumericOptions::default().set_indexed().set_fast()
}

fn date() -> DateOptions {
    DateOptions::default().set_indexed().set_fast()
}

/// The fields of the document index.
#[derive(Debug, Clone, Copy)]
pub struct DocFields {
    /// The document's key (paperless-ngx `id`).
    pub id: Field,
    /// Title, full text.
    pub title: Field,
    /// Body, full text.
    pub content: Field,
    /// Original file name, full text.
    pub original_filename: Field,
    /// Checksum, one raw term.
    pub checksum: Field,
    /// Correspondent label term.
    pub correspondent: Field,
    /// Document type label term.
    pub document_type: Field,
    /// Storage path label term.
    pub storage_path: Field,
    /// Tag label terms.
    pub tag: Field,
    /// Archive serial number.
    pub asn: Field,
    /// Page count.
    pub page_count: Field,
    /// Note count.
    pub num_notes: Field,
    /// Created (date).
    pub created: Field,
    /// Modified.
    pub modified: Field,
    /// Added.
    pub added: Field,
    /// Title, sort key (fast text).
    pub title_sort: Field,
    /// Title, CJK bigrams.
    pub bigram_title: Field,
    /// Body, CJK bigrams.
    pub bigram_content: Field,
    /// Title, whitespace chunks.
    pub simple_title: Field,
    /// Body, whitespace chunks.
    pub simple_content: Field,
    /// Body, autocomplete words.
    pub autocomplete_word: Field,
    /// Owner user id.
    pub owner_id: Field,
    /// Users the document is shared with.
    pub viewer_id: Field,
    /// Groups the document is shared with.
    pub viewer_group_id: Field,
}

impl DocFields {
    fn build() -> (Schema, Self) {
        let mut b = Schema::builder();
        let fields = Self {
            id: b.add_u64_field("id", number()),
            title: b.add_text_field("title", text(analyzers::PAPERLESS_TEXT)),
            content: b.add_text_field("content", text(analyzers::PAPERLESS_TEXT)),
            original_filename: b
                .add_text_field("original_filename", text(analyzers::PAPERLESS_TEXT)),
            checksum: b.add_text_field("checksum", text("raw")),
            correspondent: b.add_u64_field("correspondent", number()),
            document_type: b.add_u64_field("document_type", number()),
            storage_path: b.add_u64_field("storage_path", number()),
            tag: b.add_u64_field("tag", number()),
            asn: b.add_u64_field("asn", number()),
            page_count: b.add_u64_field("page_count", number()),
            num_notes: b.add_u64_field("num_notes", number()),
            created: b.add_date_field("created", date()),
            modified: b.add_date_field("modified", date()),
            added: b.add_date_field("added", date()),
            title_sort: b.add_text_field(
                "title_sort",
                text(analyzers::SIMPLE).set_fast(analyzers::SIMPLE),
            ),
            bigram_title: b.add_text_field("bigram_title", text(analyzers::BIGRAM)),
            bigram_content: b.add_text_field("bigram_content", text(analyzers::BIGRAM)),
            simple_title: b.add_text_field("simple_title", text(analyzers::SIMPLE_SEARCH)),
            simple_content: b.add_text_field("simple_content", text(analyzers::SIMPLE_SEARCH)),
            autocomplete_word: b.add_text_field("autocomplete_word", text(analyzers::AUTOCOMPLETE)),
            owner_id: b.add_u64_field("owner_id", number()),
            viewer_id: b.add_u64_field("viewer_id", number()),
            viewer_group_id: b.add_u64_field("viewer_group_id", number()),
        };
        (b.build(), fields)
    }

    /// The column → field bindings of a document batch.
    fn bindings(&self) -> Vec<(&'static str, Field)> {
        vec![
            ("id", self.id),
            ("title", self.title),
            ("title", self.title_sort),
            ("title", self.simple_title),
            ("title", self.bigram_title),
            ("content", self.content),
            ("content", self.simple_content),
            ("content", self.bigram_content),
            ("content", self.autocomplete_word),
            ("original_filename", self.original_filename),
            ("checksum", self.checksum),
            ("correspondent", self.correspondent),
            ("document_type", self.document_type),
            ("storage_path", self.storage_path),
            ("tags", self.tag),
            ("asn", self.asn),
            ("page_count", self.page_count),
            ("num_notes", self.num_notes),
            ("created", self.created),
            ("modified", self.modified),
            ("added", self.added),
            ("owner_id", self.owner_id),
            ("viewer_ids", self.viewer_id),
            ("viewer_group_ids", self.viewer_group_id),
        ]
    }

    /// The document field holding labels of `kind`.
    #[must_use]
    pub fn label_field(&self, kind: LabelKind) -> Field {
        match kind {
            LabelKind::Correspondent => self.correspondent,
            LabelKind::DocumentType => self.document_type,
            LabelKind::StoragePath => self.storage_path,
            LabelKind::Tag => self.tag,
        }
    }
}

/// Who is searching: a user and the groups they belong to now.
#[derive(Debug, Clone, Copy)]
pub struct Viewer<'a> {
    /// The user id.
    pub user: u64,
    /// The user's current group ids.
    pub groups: &'a [u64],
}

/// A document search.
#[derive(Debug, Clone, Copy, Default)]
pub struct DocQuery<'a> {
    /// Free text over title and content (Tantivy query syntax for now).
    pub text: Option<&'a str>,
    /// Labels the document must carry, every one of them.
    pub labels: &'a [(LabelKind, LabelId)],
    /// Restrict to documents this viewer may see. `None` searches everything.
    pub visible_to: Option<Viewer<'a>>,
}

/// One search hit: the document's key and its score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    /// The document key (the batch's `id`).
    pub id: u64,
    /// The relevance score.
    pub score: f32,
}

fn open_or_create(dir: Option<&Path>, schema: &Schema) -> Result<(Index, bool), SearchError> {
    let Some(dir) = dir else {
        return Ok((Index::create_in_ram(schema.clone()), false));
    };
    std::fs::create_dir_all(dir)?;
    if let Ok(index) = Index::open_in_dir(dir)
        && index.schema() == *schema
    {
        return Ok((index, false));
    }
    // Missing, unreadable or built from another schema: the index is derived
    // from Lance, so it is discarded and rebuilt rather than migrated.
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    let directory =
        MmapDirectory::open(dir).map_err(|e| SearchError::Io(std::io::Error::other(e)))?;
    Ok((
        Index::create(directory, schema.clone(), Default::default())?,
        true,
    ))
}

/// The document index.
pub struct DocIndex {
    index: Index,
    fields: DocFields,
    writer: IndexWriter<ArrowDoc>,
    reader: IndexReader,
    rebuilt: bool,
}

impl DocIndex {
    /// The Arrow schema a document batch must have: the shape of the Lance
    /// document table this index reads.
    #[must_use]
    pub fn batch_schema() -> Arc<ArrowSchema> {
        let list = DataType::List(Arc::new(ArrowField::new("item", DataType::UInt64, true)));
        let micros = DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()));
        Arc::new(ArrowSchema::new(vec![
            ArrowField::new("id", DataType::UInt64, false),
            ArrowField::new("title", DataType::Utf8, false),
            ArrowField::new("content", DataType::Utf8, true),
            ArrowField::new("original_filename", DataType::Utf8, true),
            ArrowField::new("checksum", DataType::Utf8, false),
            ArrowField::new("correspondent", DataType::UInt64, true),
            ArrowField::new("document_type", DataType::UInt64, true),
            ArrowField::new("storage_path", DataType::UInt64, true),
            ArrowField::new("tags", list.clone(), true),
            ArrowField::new("asn", DataType::UInt64, true),
            ArrowField::new("page_count", DataType::UInt64, true),
            ArrowField::new("num_notes", DataType::UInt64, false),
            ArrowField::new("created", DataType::Date32, false),
            ArrowField::new("modified", micros.clone(), false),
            ArrowField::new("added", micros, false),
            ArrowField::new("owner_id", DataType::UInt64, true),
            ArrowField::new("viewer_ids", list.clone(), true),
            ArrowField::new("viewer_group_ids", list, true),
        ]))
    }

    /// Open the index in `dir` (rebuilding it if its schema differs), or in
    /// RAM when `dir` is `None`. `language` selects the stemmer.
    ///
    /// # Errors
    /// [`SearchError`] when the directory or Tantivy fails.
    pub fn open(dir: Option<&Path>, language: Option<&str>) -> Result<Self, SearchError> {
        let (schema, fields) = DocFields::build();
        let (index, rebuilt) = open_or_create(dir, &schema)?;
        analyzers::register(&index, language);
        let writer = index.writer::<ArrowDoc>(WRITER_HEAP)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            fields,
            writer,
            reader,
            rebuilt,
        })
    }

    /// The fields.
    #[must_use]
    pub fn fields(&self) -> &DocFields {
        &self.fields
    }

    /// Whether [`Self::open`] discarded an index built from another schema.
    #[must_use]
    pub fn was_rebuilt(&self) -> bool {
        self.rebuilt
    }

    /// Replace the documents of `batch` (by `id`), commit, and make them
    /// searchable. Returns the number of documents indexed.
    ///
    /// # Errors
    /// [`SearchError::Bind`] when the batch lacks a column of
    /// [`Self::batch_schema`], or a Tantivy error.
    pub fn index_batch(&mut self, batch: &RecordBatch) -> Result<usize, SearchError> {
        let rows = ArrowRows::bind(batch, &self.fields.bindings())?;
        let ids = batch
            .column_by_name("id")
            .and_then(|c| c.as_any().downcast_ref::<UInt64Array>())
            .ok_or_else(|| BindError::MissingColumn("id".to_string()))?;
        for id in ids.iter().flatten() {
            self.writer
                .delete_term(Term::from_field_u64(self.fields.id, id));
        }
        for doc in rows.docs() {
            self.writer.add_document(doc)?;
        }
        self.commit()?;
        Ok(rows.len())
    }

    /// Remove documents by key, commit, and make the removal visible.
    ///
    /// # Errors
    /// A Tantivy error.
    pub fn delete(&mut self, ids: &[u64]) -> Result<(), SearchError> {
        for &id in ids {
            self.writer
                .delete_term(Term::from_field_u64(self.fields.id, id));
        }
        self.commit()
    }

    fn commit(&mut self) -> Result<(), SearchError> {
        self.writer.commit()?;
        self.reader.reload()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn reader_for_tests(&self) -> IndexReader {
        self.reader.clone()
    }

    /// The number of searchable documents.
    #[must_use]
    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    fn text_query(&self, text: &str) -> Result<Box<dyn Query>, SearchError> {
        let parser =
            QueryParser::for_index(&self.index, vec![self.fields.title, self.fields.content]);
        parser
            .parse_query(text)
            .map_err(|e| SearchError::Query(e.to_string()))
    }

    fn permission_filter(&self, viewer: Viewer<'_>) -> Box<dyn Query> {
        // paperless-ngx build_permission_filter: no owner, owned, shared with
        // the user, or shared with one of the user's current groups.
        let owner_any = ExistsQuery::new("owner_id".to_string(), false);
        let no_owner = BooleanQuery::new(vec![
            (Occur::Must, Box::new(AllQuery) as Box<dyn Query>),
            (Occur::MustNot, Box::new(owner_any)),
        ]);
        let term = |field: Field, value: u64| -> Box<dyn Query> {
            Box::new(TermQuery::new(
                Term::from_field_u64(field, value),
                IndexRecordOption::Basic,
            ))
        };
        let mut any: Vec<(Occur, Box<dyn Query>)> = vec![
            (Occur::Should, Box::new(no_owner)),
            (Occur::Should, term(self.fields.owner_id, viewer.user)),
            (Occur::Should, term(self.fields.viewer_id, viewer.user)),
        ];
        for &group in viewer.groups {
            any.push((Occur::Should, term(self.fields.viewer_group_id, group)));
        }
        Box::new(BooleanQuery::new(any))
    }

    fn query(&self, q: &DocQuery<'_>) -> Result<Box<dyn Query>, SearchError> {
        let mut must: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        match q.text {
            Some(text) => must.push((Occur::Must, self.text_query(text)?)),
            None => must.push((Occur::Must, Box::new(AllQuery))),
        }
        for &(kind, id) in q.labels {
            must.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_u64(self.fields.label_field(kind), id.term()),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        if let Some(viewer) = q.visible_to {
            must.push((Occur::Must, self.permission_filter(viewer)));
        }
        Ok(Box::new(BooleanQuery::new(must)))
    }

    /// The best `limit` hits, highest score first.
    ///
    /// # Errors
    /// [`SearchError::Query`] for text that does not parse, or a Tantivy error.
    pub fn search(&self, q: &DocQuery<'_>, limit: usize) -> Result<Vec<Hit>, SearchError> {
        let searcher = self.reader.searcher();
        let query = self.query(q)?;
        let top = searcher.search(&query, &TopDocs::with_limit(limit).order_by_score())?;
        let mut hits = Vec::with_capacity(top.len());
        for (score, address) in top {
            let segment = searcher.segment_reader(address.segment_ord);
            let ids = segment.fast_fields().u64("id")?;
            if let Some(id) = ids.first(address.doc_id) {
                hits.push(Hit { id, score });
            }
        }
        Ok(hits)
    }

    /// An HTML snippet of `content` (read back from Lance by the caller) with
    /// the terms of `text` highlighted, the same way paperless-ngx highlights
    /// the content field.
    ///
    /// # Errors
    /// [`SearchError::Query`] for text that does not parse, or a Tantivy error.
    pub fn snippet(&self, text: &str, content: &str) -> Result<String, SearchError> {
        let searcher = self.reader.searcher();
        let query = self.text_query(text)?;
        let generator = SnippetGenerator::create(&searcher, &query, self.fields.content)?;
        Ok(generator.snippet(content).to_html())
    }

    /// Up to `limit` autocomplete words starting with `prefix` (lowercased
    /// and ascii-folded, like the index), in term order.
    ///
    /// # Errors
    /// A Tantivy or I/O error.
    pub fn autocomplete(&self, prefix: &str, limit: usize) -> Result<Vec<String>, SearchError> {
        let mut folded = analyzers::simple();
        let mut stream = folded.token_stream(prefix);
        let Some(token) = stream.next() else {
            return Ok(Vec::new());
        };
        let prefix = token.text.clone();
        let mut words = std::collections::BTreeSet::new();
        for segment in self.reader.searcher().segment_readers() {
            let inverted = segment.inverted_index(self.fields.autocomplete_word)?;
            let mut terms = inverted
                .terms()
                .range()
                .ge(prefix.as_bytes())
                .into_stream()?;
            while terms.advance() {
                let Ok(word) = std::str::from_utf8(terms.key()) else {
                    continue;
                };
                if !word.starts_with(&prefix) {
                    break;
                }
                words.insert(word.to_string());
            }
        }
        Ok(words.into_iter().take(limit).collect())
    }
}

/// The fields of the label index.
#[derive(Debug, Clone, Copy)]
struct LabelFields {
    term: Field,
    kind: Field,
    name: Field,
    bigram_name: Field,
    simple_name: Field,
}

/// Labels searchable by text: stemmed words, whitespace chunks and CJK
/// bigrams of each name. Fed from the label table ([`crate::LabelBook::to_batch`]);
/// like the document index it stores nothing and is rebuilt from that table.
pub struct LabelIndex {
    index: Index,
    fields: LabelFields,
    reader: IndexReader,
}

impl LabelIndex {
    /// An empty label index in RAM. `language` selects the stemmer.
    ///
    /// # Errors
    /// A Tantivy error.
    pub fn new(language: Option<&str>) -> Result<Self, SearchError> {
        let mut b = Schema::builder();
        let fields = LabelFields {
            term: b.add_u64_field("term", number()),
            kind: b.add_u64_field("kind", number()),
            name: b.add_text_field("name", text(analyzers::PAPERLESS_TEXT)),
            bigram_name: b.add_text_field("bigram_name", text(analyzers::BIGRAM)),
            simple_name: b.add_text_field("simple_name", text(analyzers::SIMPLE_SEARCH)),
        };
        let index = Index::create_in_ram(b.build());
        analyzers::register(&index, language);
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            fields,
            reader,
        })
    }

    /// Replace the whole index with the labels of a label-table batch.
    ///
    /// The term and kind columns are computed from `family`, `index` and
    /// `kind`; the `name` column is indexed in place.
    ///
    /// # Errors
    /// [`SearchError::Bind`] for a batch without the label-table columns, or
    /// a Tantivy error.
    pub fn rebuild(&mut self, labels: &RecordBatch) -> Result<(), SearchError> {
        let col = |name: &str| {
            labels
                .column_by_name(name)
                .cloned()
                .ok_or_else(|| BindError::MissingColumn(name.to_string()))
        };
        let wrong = |name: &str| {
            BindError::Unsupported(
                labels
                    .column_by_name(name)
                    .map_or(DataType::Null, |c| c.data_type().clone()),
            )
        };
        let kinds = col("kind")?;
        let families = col("family")?;
        let indexes = col("index")?;
        let names = col("name")?;
        let kinds = kinds
            .as_any()
            .downcast_ref::<UInt8Array>()
            .ok_or_else(|| wrong("kind"))?;
        let families = families
            .as_any()
            .downcast_ref::<UInt16Array>()
            .ok_or_else(|| wrong("family"))?;
        let indexes = indexes
            .as_any()
            .downcast_ref::<UInt8Array>()
            .ok_or_else(|| wrong("index"))?;
        let term: UInt64Array = families
            .iter()
            .zip(indexes.iter())
            .map(|(f, i)| {
                Some(
                    LabelId {
                        family: f?,
                        index: i?,
                    }
                    .term(),
                )
            })
            .collect();
        let kind: UInt64Array = kinds.iter().map(|k| k.map(u64::from)).collect();
        let columns: Vec<ArrayRef> = vec![Arc::new(term), Arc::new(kind), names];
        let schema = ArrowSchema::new(vec![
            ArrowField::new("term", DataType::UInt64, true),
            ArrowField::new("kind", DataType::UInt64, true),
            ArrowField::new("name", DataType::Utf8, false),
        ]);
        let batch = RecordBatch::try_new(Arc::new(schema), columns)?;
        let rows = ArrowRows::bind(
            &batch,
            &[
                ("term", self.fields.term),
                ("kind", self.fields.kind),
                ("name", self.fields.name),
                ("name", self.fields.bigram_name),
                ("name", self.fields.simple_name),
            ],
        )?;
        let mut writer = self.index.writer::<ArrowDoc>(WRITER_HEAP)?;
        writer.delete_all_documents()?;
        for doc in rows.docs() {
            writer.add_document(doc)?;
        }
        writer.commit()?;
        self.reader.reload()?;
        Ok(())
    }

    /// Labels of `kind` whose name matches `text` (stemmed words, whitespace
    /// chunks, or CJK bigrams), best match first.
    ///
    /// # Errors
    /// [`SearchError::Query`] for text that does not parse, or a Tantivy error.
    pub fn lookup(
        &self,
        kind: LabelKind,
        text: &str,
        limit: usize,
    ) -> Result<Vec<LabelId>, SearchError> {
        let parser = QueryParser::for_index(
            &self.index,
            vec![
                self.fields.name,
                self.fields.simple_name,
                self.fields.bigram_name,
            ],
        );
        let matched = parser
            .parse_query(text)
            .map_err(|e| SearchError::Query(e.to_string()))?;
        let query = BooleanQuery::new(vec![
            (Occur::Must, matched),
            (
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_u64(self.fields.kind, u64::from(kind.code())),
                    IndexRecordOption::Basic,
                )),
            ),
        ]);
        let searcher = self.reader.searcher();
        let top = searcher.search(&query, &TopDocs::with_limit(limit).order_by_score())?;
        let mut out = Vec::with_capacity(top.len());
        for (_, address) in top {
            let terms = searcher
                .segment_reader(address.segment_ord)
                .fast_fields()
                .u64("term")?;
            if let Some(id) = terms.first(address.doc_id).and_then(LabelId::from_term) {
                out.push(id);
            }
        }
        Ok(out)
    }
}
