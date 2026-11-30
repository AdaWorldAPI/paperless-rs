//! The four text analyzers of paperless-ngx's search, rebuilt on native
//! Tantivy, plus the CJK bigram tokenizer.
//!
//! Each analyzer mirrors one in paperless-ngx `src/documents/search/_tokenizer.py`
//! with the same tokenizer and filters in the same order, so a document and a
//! query fold to the same terms on both sides:
//!
//! | name | paperless-ngx | here |
//! | --- | --- | --- |
//! | `paperless_text` | simple → remove_long(129) → lowercase → ascii_fold [→ stemmer] | same |
//! | `simple_analyzer` | simple → lowercase → ascii_fold | same (also the fast-field tokenizer of the sort fields) |
//! | `simple_search_analyzer` | regex `\S+` → remove_long(129) → lowercase → ascii_fold | same |
//! | `bigram_analyzer` | ngram(2,2) → lowercase, fed `" ".join(cjk runs)` | [`CjkBigramTokenizer`] → lowercase, fed the whole text |
//! | `autocomplete` | (Python: simple → lowercase → ascii_fold, one string per word) | the same chain, applied by the index to the content column |
//!
//! The bigram row is the one place the shape differs. paperless-ngx builds a
//! new string of the CJK runs joined by single spaces and n-grams that.
//! [`CjkBigramTokenizer`] walks the runs inside the original text and emits
//! exactly the bigrams the joined string would produce, so no joined string
//! is ever built.

use std::str::CharIndices;

use regex::Regex;
use tantivy::Index;
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RegexTokenizer, RemoveLongFilter, SimpleTokenizer,
    Stemmer, TextAnalyzer, Token, TokenStream, Tokenizer,
};

/// `Document.title` is `max_length=128`, so paperless-ngx passes 129 to
/// Tantivy's `RemoveLongFilter`, which keeps tokens shorter than the limit:
/// up to 128 bytes.
pub const TOKEN_REMOVE_LONG_LIMIT: usize = 129;

/// The registered analyzer names, as the schema refers to them.
pub const PAPERLESS_TEXT: &str = "paperless_text";
/// See [`PAPERLESS_TEXT`].
pub const SIMPLE: &str = "simple_analyzer";
/// See [`PAPERLESS_TEXT`].
pub const SIMPLE_SEARCH: &str = "simple_search_analyzer";
/// See [`PAPERLESS_TEXT`].
pub const BIGRAM: &str = "bigram_analyzer";
/// See [`PAPERLESS_TEXT`].
pub const AUTOCOMPLETE: &str = "autocomplete_analyzer";

/// The CJK character class paperless-ngx uses (`_query.py` `_CJK_RE`).
const CJK_PATTERN: &str = r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}ーｰ〆ﾞﾟ]+";

/// Map an ISO 639-1 code or language name to a Snowball stemmer, the table in
/// paperless-ngx `_tokenizer.py` `_LANGUAGE_MAP`. `None` disables stemming.
#[must_use]
pub fn stemmer_language(code: &str) -> Option<Language> {
    Some(match code.to_ascii_lowercase().as_str() {
        "ar" | "arabic" => Language::Arabic,
        "da" | "danish" => Language::Danish,
        "nl" | "dutch" => Language::Dutch,
        "en" | "english" => Language::English,
        "fi" | "finnish" => Language::Finnish,
        "fr" | "french" => Language::French,
        "de" | "german" => Language::German,
        "el" | "greek" => Language::Greek,
        "hu" | "hungarian" => Language::Hungarian,
        "it" | "italian" => Language::Italian,
        "no" | "norwegian" => Language::Norwegian,
        "pt" | "portuguese" => Language::Portuguese,
        "ro" | "romanian" => Language::Romanian,
        "ru" | "russian" => Language::Russian,
        "es" | "spanish" => Language::Spanish,
        "sv" | "swedish" => Language::Swedish,
        "ta" | "tamil" => Language::Tamil,
        "tr" | "turkish" => Language::Turkish,
        _ => return None,
    })
}

/// The main full-text analyzer (content, title, original filename, label
/// names): simple → remove_long(129) → lowercase → ascii_fold, then a
/// Snowball stemmer when `language` maps to one.
#[must_use]
pub fn paperless_text(language: Option<&str>) -> TextAnalyzer {
    let builder = TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(TOKEN_REMOVE_LONG_LIMIT))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .dynamic();
    match language.and_then(stemmer_language) {
        Some(lang) => builder.filter_dynamic(Stemmer::new(lang)).build(),
        None => builder.build(),
    }
}

/// simple → lowercase → ascii_fold: the sort fields, and (with the same
/// chain) autocomplete words.
#[must_use]
pub fn simple() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build()
}

/// Non-whitespace chunks → remove_long(129) → lowercase → ascii_fold: the
/// substring-search fields `simple_title` / `simple_content`.
#[must_use]
pub fn simple_search() -> TextAnalyzer {
    // A constant pattern; it compiles, which the analyzer tests exercise.
    let chunks = RegexTokenizer::new(r"\S+").unwrap_or_else(|_| unreachable!());
    TextAnalyzer::builder(chunks)
        .filter(RemoveLongFilter::limit(TOKEN_REMOVE_LONG_LIMIT))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build()
}

/// CJK bigrams → lowercase.
#[must_use]
pub fn bigram() -> TextAnalyzer {
    TextAnalyzer::builder(CjkBigramTokenizer::new())
        .filter(LowerCaser)
        .build()
}

/// Register every analyzer on `index`. Tantivy does not persist analyzers, so
/// this runs on every open.
pub fn register(index: &Index, language: Option<&str>) {
    let t = index.tokenizers();
    t.register(PAPERLESS_TEXT, paperless_text(language));
    t.register(SIMPLE, simple());
    t.register(SIMPLE_SEARCH, simple_search());
    t.register(BIGRAM, bigram());
    t.register(AUTOCOMPLETE, simple());
    index.fast_field_tokenizer().register(SIMPLE, simple());
}

/// Character bigrams over the CJK runs of a text, as if the runs were joined
/// by single spaces.
///
/// paperless-ngx indexes `ngram(2,2)` over `" ".join(cjk_runs)`; with the runs
/// 日本 and 東京 that is 日本, `本 `, ` 東`, 東京. This tokenizer emits the same
/// sequence, every token at position 0 as Tantivy's `NgramTokenizer` does, by
/// walking the runs in the original text. A bigram that spans the virtual
/// space takes its offsets from the two characters it joins.
#[derive(Clone)]
pub struct CjkBigramTokenizer {
    runs: Regex,
    token: Token,
}

impl CjkBigramTokenizer {
    /// A tokenizer for paperless-ngx's CJK character class.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // A constant pattern; it compiles, which the bigram tests exercise.
            runs: Regex::new(CJK_PATTERN).unwrap_or_else(|_| unreachable!()),
            token: Token::default(),
        }
    }
}

impl Default for CjkBigramTokenizer {
    fn default() -> Self {
        Self::new()
    }
}

/// One character of the virtual joined string: a real character with its
/// byte range in the text, or the single space between two runs.
#[derive(Clone, Copy)]
enum Unit {
    Char { from: usize, to: usize },
    Gap { at: usize },
}

impl Unit {
    fn from(self) -> usize {
        match self {
            Self::Char { from, .. } => from,
            Self::Gap { at } => at,
        }
    }
    fn to(self) -> usize {
        match self {
            Self::Char { to, .. } => to,
            Self::Gap { at } => at,
        }
    }
}

/// The token stream of [`CjkBigramTokenizer`].
pub struct CjkBigramStream<'a> {
    text: &'a str,
    runs: regex::Matches<'a, 'a>,
    chars: Option<(usize, CharIndices<'a>)>,
    pending_gap: bool,
    prev: Option<Unit>,
    token: &'a mut Token,
}

impl CjkBigramStream<'_> {
    /// The next unit of the virtual joined string.
    fn next_unit(&mut self) -> Option<Unit> {
        loop {
            if let Some((base, chars)) = &mut self.chars {
                if let Some((i, c)) = chars.next() {
                    let from = *base + i;
                    return Some(Unit::Char {
                        from,
                        to: from + c.len_utf8(),
                    });
                }
                self.chars = None;
                self.pending_gap = true;
            }
            let m = self.runs.next()?;
            if self.pending_gap {
                self.pending_gap = false;
                self.chars = Some((m.start(), self.text[m.start()..m.end()].char_indices()));
                return Some(Unit::Gap { at: m.start() });
            }
            self.chars = Some((m.start(), self.text[m.start()..m.end()].char_indices()));
        }
    }

    fn push(&mut self, u: Unit) {
        match u {
            Unit::Char { from, to } => self.token.text.push_str(&self.text[from..to]),
            Unit::Gap { .. } => self.token.text.push(' '),
        }
    }
}

impl Tokenizer for CjkBigramTokenizer {
    type TokenStream<'a> = CjkBigramStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> CjkBigramStream<'a> {
        let Self { runs, token } = self;
        token.reset();
        CjkBigramStream {
            text,
            runs: runs.find_iter(text),
            chars: None,
            pending_gap: false,
            prev: None,
            token,
        }
    }
}

impl TokenStream for CjkBigramStream<'_> {
    fn advance(&mut self) -> bool {
        let first = match self.prev.take() {
            Some(u) => u,
            None => match self.next_unit() {
                Some(u) => u,
                None => return false,
            },
        };
        let Some(second) = self.next_unit() else {
            return false;
        };
        self.token.text.clear();
        self.push(first);
        self.push(second);
        self.token.offset_from = first.from();
        self.token.offset_to = second.to();
        self.token.position = 0;
        self.prev = Some(second);
        true
    }

    fn token(&self) -> &Token {
        self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        self.token
    }
}

#[cfg(test)]
mod tests {
    use tantivy::tokenizer::NgramTokenizer;

    use super::*;

    fn tokens(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
        let mut s = analyzer.token_stream(text);
        let mut out = Vec::new();
        while let Some(t) = s.next() {
            out.push(t.text.clone());
        }
        out
    }

    /// The reference: paperless-ngx's own recipe, joined string and all.
    fn reference_bigrams(text: &str) -> Vec<(String, usize)> {
        let runs = Regex::new(CJK_PATTERN).expect("pattern");
        let joined: Vec<&str> = runs.find_iter(text).map(|m| m.as_str()).collect();
        let joined = joined.join(" ");
        let mut ngram = NgramTokenizer::new(2, 2, false).expect("ngram");
        let mut s = ngram.token_stream(&joined);
        let mut out = Vec::new();
        while let Some(t) = s.next() {
            out.push((t.text.clone(), t.position));
        }
        out
    }

    fn cjk_bigrams(text: &str) -> Vec<(String, usize)> {
        let mut tok = CjkBigramTokenizer::new();
        let mut s = tok.token_stream(text);
        let mut out = Vec::new();
        while let Some(t) = s.next() {
            out.push((t.text.clone(), t.position));
        }
        out
    }

    #[test]
    fn cjk_bigrams_equal_ngrams_over_the_joined_runs() {
        for text in [
            "日本と東京",
            "Invoice 日本 2024 東京タワー end",
            "請求書",
            "日 本",
            "a 日 b",
            "한국어 텍스트",
            "ｶﾀｶﾅ ﾊﾟﾝ",
            "",
            "plain latin only",
        ] {
            assert_eq!(cjk_bigrams(text), reference_bigrams(text), "text {text:?}");
        }
        // Not vacuous: the multi-run case really emits a bigram across the gap.
        assert!(cjk_bigrams("日本 x 東京").iter().any(|(t, _)| t == "本 "));
    }

    #[test]
    fn cjk_bigram_offsets_point_into_the_original_text() {
        let text = "ab 日本 cd 東京";
        let mut tok = CjkBigramTokenizer::new();
        let mut s = tok.token_stream(text);
        let mut spans = Vec::new();
        while let Some(t) = s.next() {
            spans.push((t.text.clone(), t.offset_from, t.offset_to));
        }
        assert_eq!(spans[0], ("日本".to_string(), 3, 9));
        // The gap bigram starts at its first character and ends at the gap.
        assert_eq!(spans[1].0, "本 ");
        assert_eq!(&text[spans[1].1..spans[1].1 + 3], "本");
    }

    #[test]
    fn paperless_text_folds_and_stems_like_paperless_ngx() {
        let mut en = paperless_text(Some("en"));
        assert_eq!(tokens(&mut en, "Invoices INVOICED"), ["invoic", "invoic"]);
        let mut de = paperless_text(Some("de"));
        assert_eq!(tokens(&mut de, "Straße"), ["strass"]);
        let mut plain = paperless_text(None);
        assert_eq!(
            tokens(&mut plain, "Straße Invoices"),
            ["strasse", "invoices"]
        );
        // An unknown language disables stemming instead of failing.
        let mut unknown = paperless_text(Some("klingon"));
        assert_eq!(tokens(&mut unknown, "Invoices"), ["invoices"]);
    }

    #[test]
    fn remove_long_keeps_128_bytes_and_drops_129() {
        // Tantivy keeps a token shorter than the limit; paperless-ngx passes
        // 129 so a 128-character title survives as one term.
        let kept = "a".repeat(TOKEN_REMOVE_LONG_LIMIT - 1);
        let dropped = "b".repeat(TOKEN_REMOVE_LONG_LIMIT);
        let mut a = paperless_text(None);
        assert_eq!(
            tokens(&mut a, &format!("{kept} {dropped} ok")),
            [kept.as_str(), "ok"]
        );
    }

    #[test]
    fn simple_search_keeps_punctuation_inside_chunks() {
        let mut a = simple_search();
        assert_eq!(
            tokens(&mut a, "INV-2024/07 Ärger"),
            ["inv-2024/07", "arger"]
        );
    }

    #[test]
    fn language_table_covers_paperless_ngx_and_nothing_else() {
        assert_eq!(stemmer_language("DE"), Some(Language::German));
        assert_eq!(stemmer_language("german"), Some(Language::German));
        assert_eq!(stemmer_language("ja"), None);
    }
}
