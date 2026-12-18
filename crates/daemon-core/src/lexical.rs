//! Multilingual lexical tokenization, structured code extraction, and RRF fusion
//! shared by Recall and future Knowledge Base retrieval.

use std::collections::HashSet;

const RRF_K: f32 = 60.0;
const CODE_MATCH_BOOST: f32 = 0.05;
const MAX_FTS_QUERY_TERMS: usize = 64;

const QUERY_STOPWORDS: &[&str] = &[
    // English function words
    "a",
    "about",
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "been",
    "but",
    "by",
    "can",
    "did",
    "do",
    "does",
    "for",
    "from",
    "had",
    "has",
    "have",
    "how",
    "i",
    "in",
    "into",
    "is",
    "it",
    "my",
    "not",
    "of",
    "on",
    "or",
    "our",
    "should",
    "that",
    "the",
    "this",
    "to",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "who",
    "will",
    "with",
    "would",
    "you",
    "your",
    // Spanish / French / German / Portuguese function words
    "al",
    "au",
    "auf",
    "aux",
    "da",
    "das",
    "de",
    "del",
    "dem",
    "den",
    "der",
    "des",
    "die",
    "do",
    "du",
    "ein",
    "eine",
    "einen",
    "el",
    "en",
    "es",
    "et",
    "fur",
    "für",
    "im",
    "la",
    "le",
    "les",
    "los",
    "no",
    "para",
    "por",
    "que",
    "se",
    "un",
    "una",
    "und",
    "une",
    "von",
    "wir",
    "zu",
    // Common Chinese / Japanese interrogative & filler bigrams/particles
    "一下",
    "什么",
    "怎么",
    "哪里",
    "哪儿",
    "请问",
    "帮我",
    "查一",
    "知道",
    "记得",
    "有没有",
    "是否",
    "那个",
    "这个",
    "哪些",
    "哪个",
    "之前",
    "以前",
    "曾经",
    "讨论",
    "聊过",
    "说过",
    "の",
    "は",
    "に",
    "を",
    "が",
    "で",
    "と",
    "た",
    "て",
    "だ",
    "です",
    "ます",
    "あり",
    "りま",
    "どこ",
    "なに",
    "いつ",
];

/// Returns `true` for CJK ideographs, Japanese kana, and Korean Hangul characters.
#[must_use]
pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{309F}' // Hiragana
            | '\u{30A0}'..='\u{30FF}' // Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{3400}'..='\u{4DBF}' // CJK Unified Ideographs Extension A
            | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{F900}'..='\u{FAFF}' // CJK Compatibility Ideographs
            | '\u{20000}'..='\u{2FA1F}' // CJK Extensions B..F & Compatibility Supplement
    )
}

/// Extracts structured ASCII alphanumeric codes (such as `LP-832-A`, `GDN-417-Q`, `A17`, `v2.1`)
/// without fusing adjacent CJK characters or treating plain numbers like `2025` as exact codes.
pub(crate) fn codes(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .map(|token| token.trim_matches(['-', '_', '.']))
        .filter(|token| {
            token.len() >= 3
                && token.bytes().any(|byte| byte.is_ascii_alphabetic())
                && token.bytes().any(|byte| byte.is_ascii_digit())
        })
}

/// Produces whitespace-separated lexical tokens suitable for SQLite FTS5 (`unicode61` with `_`
/// kept as a token character):
/// - CJK runs emit overlapping bigrams (or single characters for 1-char runs).
/// - Non-CJK words emit lowercased words; compound ASCII codes/identifiers emit both a joined
///   `_`-normalized token (e.g. `lp_832_a`) and their sub-segments.
#[must_use]
pub(crate) fn tokenize_for_fts(text: &str) -> String {
    let tokens = extract_tokens(text);
    tokens.join(" ")
}

/// Builds a safe FTS5 `OR` query string from user/model search text.
/// Returns `None` when no indexable tokens are present.
#[must_use]
pub(crate) fn build_fts_query(query: &str) -> Option<String> {
    let raw = extract_tokens(query);
    if raw.is_empty() {
        return None;
    }
    let mut filtered = Vec::new();
    let mut seen = HashSet::new();
    for token in &raw {
        if !is_query_stopword(token) && seen.insert(token.as_str()) {
            filtered.push(token.as_str());
            if filtered.len() >= MAX_FTS_QUERY_TERMS {
                break;
            }
        }
    }
    let chosen: Vec<&str> = if filtered.is_empty() {
        let mut fallback = Vec::new();
        let mut fallback_seen = HashSet::new();
        for token in &raw {
            if fallback_seen.insert(token.as_str()) {
                fallback.push(token.as_str());
                if fallback.len() >= MAX_FTS_QUERY_TERMS {
                    break;
                }
            }
        }
        fallback
    } else {
        filtered
    };
    let expr = chosen
        .into_iter()
        .map(quote_fts_term)
        .collect::<Vec<_>>()
        .join(" OR ");
    Some(expr)
}

/// Returns `true` when the query consists exclusively of structured code tokens (such as
/// `"LP-832-Z"` or `"GDN-417-R"`), with no surrounding prose terms.
#[must_use]
pub(crate) fn is_pure_code_query(query: &str) -> bool {
    let mut has_code = false;
    let mut remainder = query.to_owned();
    for code in codes(query) {
        has_code = true;
        remainder = remainder.replacen(code, " ", 1);
    }
    has_code && extract_tokens(&remainder).is_empty()
}

/// Counts how many distinct query tokens appear in a passage, used to pick the most relevant
/// passage slice within a long message when lexical matching drives the hit.
#[must_use]
pub(crate) fn passage_lexical_overlap(query_tokens: &[String], passage: &str) -> usize {
    if query_tokens.is_empty() {
        return 0;
    }
    let passage_tokens: HashSet<String> = extract_tokens(passage).into_iter().collect();
    query_tokens
        .iter()
        .filter(|token| passage_tokens.contains(*token))
        .count()
}

/// Extracts deduplicated non-stopword query tokens for passage selection.
#[must_use]
pub(crate) fn query_tokens(query: &str) -> Vec<String> {
    let raw = extract_tokens(query);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for token in raw {
        if !is_query_stopword(&token) && seen.insert(token.clone()) {
            out.push(token);
        }
    }
    out
}

/// Computes Reciprocal Rank Fusion score combining lexical BM25 rank, vector similarity rank,
/// and exact structured code hits.
#[must_use]
pub(crate) fn rrf_score(
    lexical_rank: Option<usize>,
    vector_rank: Option<usize>,
    code_hits: usize,
) -> f32 {
    let lexical = lexical_rank.map_or(0.0, |rank| 1.0 / (RRF_K + 1.0 + rank as f32));
    let vector = vector_rank.map_or(0.0, |rank| 1.0 / (RRF_K + 1.0 + rank as f32));
    lexical + vector + (code_hits as f32) * CODE_MATCH_BOOST
}

fn is_query_stopword(token: &str) -> bool {
    QUERY_STOPWORDS.contains(&token)
}

fn quote_fts_term(term: &str) -> String {
    let escaped = term.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

fn extract_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if is_cjk(c) {
            let mut run = Vec::new();
            while let Some(&next) = chars.peek() {
                if is_cjk(next) {
                    run.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            if run.len() == 1 {
                tokens.push(run[0].to_string());
            } else {
                for pair in run.windows(2) {
                    let mut bigram = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
                    bigram.push(pair[0]);
                    bigram.push(pair[1]);
                    tokens.push(bigram);
                }
            }
        } else if c.is_alphanumeric() {
            let mut word = String::new();
            while let Some(&next) = chars.peek() {
                if !is_cjk(next) && (next.is_alphanumeric() || matches!(next, '-' | '_' | '.')) {
                    word.push(next);
                    chars.next();
                } else {
                    break;
                }
            }
            let trimmed = word.trim_matches(['-', '_', '.']);
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_lowercase();
            let segments: Vec<&str> = lower
                .split(['-', '_', '.'])
                .filter(|seg| !seg.is_empty())
                .collect();
            if segments.len() > 1 {
                tokens.push(segments.join("_"));
                for seg in segments {
                    tokens.push(seg.to_owned());
                }
            } else if let Some(&single) = segments.first() {
                tokens.push(single.to_owned());
            }
        } else {
            chars.next();
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::{build_fts_query, codes, is_pure_code_query, rrf_score, tokenize_for_fts};

    #[test]
    fn codes_extract_ascii_identifiers_adjacent_to_cjk_and_skip_plain_numbers() {
        assert_eq!(
            codes("查一下订单LP-832-A的进度").collect::<Vec<_>>(),
            vec!["LP-832-A"]
        );
        assert_eq!(
            codes("订单LP-832-A已发货").collect::<Vec<_>>(),
            vec!["LP-832-A"]
        );
        assert!(codes("上周3个方案").next().is_none());
        assert!(codes("roadmap for 2025").next().is_none());
        assert_eq!(
            codes("A17 summer and GDN-417-Q").collect::<Vec<_>>(),
            vec!["A17", "GDN-417-Q"]
        );
        assert_eq!(codes("升级到v2.1版本").collect::<Vec<_>>(), vec!["v2.1"]);
    }

    #[test]
    fn tokenizer_produces_cjk_bigrams_and_compound_codes() {
        let tokenized = tokenize_for_fts("查一下订单LP-832-A的进度");
        assert!(tokenized.contains("订单"), "{tokenized}");
        assert!(tokenized.contains("lp_832_a"), "{tokenized}");
        assert!(tokenized.contains("进度"), "{tokenized}");
    }

    #[test]
    fn fts_query_drops_english_stopwords_and_detects_pure_code_queries() {
        let query = build_fts_query("whale migration in the north Atlantic").unwrap();
        assert!(!query.contains("\"the\""), "{query}");
        assert!(!query.contains("\"in\""), "{query}");
        assert!(query.contains("\"whale\""), "{query}");
        assert!(is_pure_code_query("LP-832-Z"));
        assert!(!is_pure_code_query("查一下订单LP-832-A的进度"));
        assert!(!is_pure_code_query("上周3个方案"));
    }

    #[test]
    fn rrf_boosts_hybrid_and_exact_code_hits() {
        let vector_only = rrf_score(None, Some(0), 0);
        let hybrid = rrf_score(Some(0), Some(0), 0);
        let exact_code = rrf_score(None, Some(5), 1);
        assert!(hybrid > vector_only);
        assert!(exact_code > hybrid);
    }
}
