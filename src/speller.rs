//! The speller API of divvun-worker-speller, answered from the proofing
//! bundle's pipeline as MacDivvun spellchecks from a `.drb`: the pipeline's
//! spelling errors are the misspellings, and every other error is grammar.

use std::collections::HashSet;

use divvun_fst::tokenizer::Tokenize;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct SpellerInput {
    pub text: String,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct SpellerResponse {
    pub text: String,
    pub results: Vec<SpellerResult>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct SpellerResult {
    pub word: String,
    pub is_correct: bool,
    pub suggestions: Vec<SpellerSuggestion>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
pub struct SpellerSuggestion {
    pub value: String,
    pub weight: f32,
}

/// An error in the pipeline's output, run with the `utf-8` encoding so that
/// `start` and `end` are byte offsets into the text it checked.
#[derive(Deserialize, Debug, Clone)]
pub struct PipelineError {
    pub form: String,
    pub error_id: String,
    pub start: usize,
    pub end: usize,
    #[serde(default)]
    pub suggestions: Vec<String>,
}

pub fn is_spelling_error(error_id: &str) -> bool {
    matches!(error_id, "typo" | "spelling-error")
}

/// Whether `text` has a word for the speller to check, so that text without
/// one is answered without running the pipeline.
pub fn has_words(text: &str) -> bool {
    text.word_indices().next().is_some()
}

/// The text the pipeline checks for a request's text, and where it starts
/// in that text.
///
/// The pipeline drops leading whitespace and NULs, and writes a carriage
/// return as `r` and a backslash as two, so its offsets would drift from
/// the request's. Leading whitespace is left out, and each of those
/// characters becomes a space, which splits words as it did.
pub struct PipelineInput {
    pub offset: usize,
    pub text: String,
}

impl PipelineInput {
    pub fn new(text: &str) -> Self {
        let trimmed = text.trim_start();
        PipelineInput {
            offset: text.len() - trimmed.len(),
            text: trimmed.replace(['\r', '\0', '\\'], " "),
        }
    }
}

/// A spelling error, at byte offsets into the request's text.
#[derive(Debug, Clone, PartialEq)]
pub struct Misspelling {
    pub start: usize,
    pub end: usize,
    pub suggestions: Vec<String>,
}

/// The spelling errors among `errors`, the pipeline's errors over `input`.
///
/// An error whose form is not the text at its offsets is left out, so that
/// a pipeline that changes the text in another way marks no wrong word.
pub fn misspellings(input: &PipelineInput, errors: Vec<PipelineError>) -> Vec<Misspelling> {
    errors
        .into_iter()
        .filter(|e| is_spelling_error(&e.error_id))
        .filter(|e| {
            let found = input.text.get(e.start..e.end) == Some(e.form.as_str());
            if !found {
                tracing::warn!(
                    "speller: {} {:?} is not at {}..{} of the checked text",
                    e.error_id,
                    e.form,
                    e.start,
                    e.end
                );
            }
            found
        })
        .map(|e| Misspelling {
            start: input.offset + e.start,
            end: input.offset + e.end,
            suggestions: e.suggestions,
        })
        .collect()
}

/// Checks each word of `text`, split as divvun-worker-speller split it.
///
/// A word that a misspelling overlaps is misspelt, unless it has no
/// letters, which divvunspell always takes as correct. It takes the
/// misspelling's suggestions only when that spans exactly the word, since a
/// suggestion for a longer or shorter span would not replace the word.
/// The pipeline gives no weights, so a suggestion's weight is its place in
/// the pipeline's order, lowest first, as divvunspell's weights also rank.
pub fn check(text: &str, misspellings: &[Misspelling]) -> Vec<SpellerResult> {
    text.word_indices()
        .map(|(start, word)| {
            let end = start + word.len();
            let misspelling = match word.chars().any(char::is_alphabetic) {
                true => misspellings.iter().find(|m| m.start < end && start < m.end),
                false => None,
            };
            let suggestions = match misspelling {
                Some(m) if m.start == start && m.end == end => ranked(&m.suggestions),
                _ => Vec::new(),
            };
            SpellerResult {
                word: word.to_string(),
                is_correct: misspelling.is_none(),
                suggestions,
            }
        })
        .collect()
}

fn ranked(suggestions: &[String]) -> Vec<SpellerSuggestion> {
    let mut seen = HashSet::new();
    suggestions
        .iter()
        .filter(|s| seen.insert(s.as_str()))
        .enumerate()
        .map(|(rank, value)| SpellerSuggestion {
            value: value.clone(),
            weight: rank as f32,
        })
        .collect()
}

pub const PAGE: &str = r#"
<!doctype html>
<html>
<head>
<title>Divvun Speller</title>
<meta charset="utf-8">
<style>
.container {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 16px;
}

</style>
</head>
<body>
<div class="container">
<h2>Language: %LANG%</h2>
<textarea class="text"></textarea>
<div>
Result:
<pre class="result"></pre>
</div>
<button class="doit">
Run speller
</button>
<script>
document.querySelector(".doit").addEventListener("click", () => {
    const text = document.querySelector(".text").value;
    fetch(location.href, {
        method: "POST",
        headers: {
            "Content-Type": "application/json",
        },
        body: JSON.stringify({ text }),
    }).then((r) => r.json()).then((r) => {
        document.querySelector(".result").textContent = JSON.stringify(r, null, 2);
    });
});
</script>
</div>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn error(id: &str, input: &PipelineInput, form: &str, suggestions: &[&str]) -> PipelineError {
        let start = input.text.find(form).unwrap();
        PipelineError {
            form: form.to_string(),
            error_id: id.to_string(),
            start,
            end: start + form.len(),
            suggestions: suggestions.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn misspelling(text: &str, word: &str, suggestions: &[&str]) -> Misspelling {
        let start = text.find(word).unwrap();
        Misspelling {
            start,
            end: start + word.len(),
            suggestions: suggestions.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn suggestion(value: &str, weight: f32) -> SpellerSuggestion {
        SpellerSuggestion {
            value: value.to_string(),
            weight,
        }
    }

    #[test]
    fn spelling_ids_are_typo_and_spelling_error() {
        assert!(is_spelling_error("typo"));
        assert!(is_spelling_error("spelling-error"));
        assert!(!is_spelling_error("msyn-agr"));
        assert!(!is_spelling_error("real-word"));
        assert!(!is_spelling_error("typos"));
    }

    #[test]
    fn grammar_errors_are_not_misspellings() {
        let input = PipelineInput::new("ein stórur hus vid");
        let errors = vec![
            error("msyn-gender", &input, "ein stórur hus", &["eitt stórt hús"]),
            error("typo", &input, "vid", &["við"]),
            error("spelling-error", &input, "hus", &["hús"]),
        ];
        let found = misspellings(&input, errors);
        assert_eq!(
            found,
            vec![
                misspelling("ein stórur hus vid", "vid", &["við"]),
                misspelling("ein stórur hus vid", "hus", &["hús"]),
            ]
        );
    }

    #[test]
    fn the_pipeline_is_given_text_its_offsets_keep() {
        let text = " \n\tMun lean\r\nboahtan\\ruoktot\0gilla  ";
        let input = PipelineInput::new(text);
        assert_eq!(input.offset, 3);
        assert_eq!(input.text, "Mun lean \nboahtan ruoktot gilla  ");
        assert_eq!(text.len() - input.offset, input.text.len());

        let errors = vec![
            error("typo", &input, "boahtan", &["boahtán"]),
            error("typo", &input, "gilla", &["giella"]),
        ];
        assert_eq!(
            misspellings(&input, errors),
            vec![
                misspelling(text, "boahtan", &["boahtán"]),
                misspelling(text, "gilla", &["giella"]),
            ]
        );
    }

    #[test]
    fn an_error_not_where_its_form_is_is_left_out() {
        let input = PipelineInput::new("Mun lean boahtan");
        let mut moved = error("typo", &input, "boahtan", &["boahtán"]);
        moved.start -= 1;
        moved.end -= 1;
        assert!(misspellings(&input, vec![moved]).is_empty());
    }

    #[test]
    fn words_without_misspellings_are_correct_without_suggestions() {
        let results = check("Hetta er gott.", &[]);
        let words = results.iter().map(|r| r.word.as_str()).collect::<Vec<_>>();
        assert_eq!(words, ["Hetta", "er", "gott"]);
        assert!(
            results
                .iter()
                .all(|r| r.is_correct && r.suggestions.is_empty())
        );
    }

    #[test]
    fn a_misspelling_marks_its_word_with_ranked_suggestions() {
        let text = "Hetta er vid gott.";
        let results = check(text, &[misspelling(text, "vid", &["við", "vit"])]);
        assert!(results[0].is_correct);
        assert!(results[1].is_correct);
        assert_eq!(
            results[2],
            SpellerResult {
                word: "vid".to_string(),
                is_correct: false,
                suggestions: vec![suggestion("við", 0.0), suggestion("vit", 1.0)],
            }
        );
        assert!(results[3].is_correct);
    }

    #[test]
    fn offsets_are_bytes_of_non_ascii_text() {
        let text = "Ćáhppes sámegiella bárdni";
        let results = check(text, &[misspelling(text, "bárdni", &["bárdni"])]);
        assert!(results[0].is_correct);
        assert!(results[1].is_correct);
        assert!(!results[2].is_correct);
        assert_eq!(results[2].word, "bárdni");
    }

    #[test]
    fn a_misspelling_over_several_words_marks_each_without_suggestions() {
        let text = "Hetta rein er";
        let results = check(text, &[misspelling(text, "Hetta rein", &["Hettarein"])]);
        let words = results.iter().map(|r| r.word.as_str()).collect::<Vec<_>>();
        assert_eq!(words, ["Hetta", "rein", "er"]);
        assert!(!results[0].is_correct && results[0].suggestions.is_empty());
        assert!(!results[1].is_correct && results[1].suggestions.is_empty());
        assert!(results[2].is_correct);
    }

    #[test]
    fn a_misspelling_within_a_word_marks_it_without_suggestions() {
        let text = "boahtan,gilla.bodii";
        let results = check(text, &[misspelling(text, "bodii", &["bođii"])]);
        let words = results.iter().map(|r| r.word.as_str()).collect::<Vec<_>>();
        assert_eq!(words, ["boahtan", "gilla.bodii"]);
        assert!(results[0].is_correct);
        assert!(!results[1].is_correct && results[1].suggestions.is_empty());
    }

    #[test]
    fn words_without_letters_are_correct() {
        let text = "62° norður og 49.267 fólk";
        let results = check(
            text,
            &[
                misspelling(text, "62°", &["62"]),
                misspelling(text, "49.267", &[]),
            ],
        );
        let words = results.iter().map(|r| r.word.as_str()).collect::<Vec<_>>();
        assert_eq!(words, ["62", "norður", "og", "49.267", "fólk"]);
        assert!(
            results
                .iter()
                .all(|r| r.is_correct && r.suggestions.is_empty())
        );
    }

    #[test]
    fn duplicate_suggestions_keep_their_first_rank() {
        let results = check(
            "vid",
            &[misspelling("vid", "vid", &["við", "vit", "við", "vil"])],
        );
        assert_eq!(
            results[0].suggestions,
            vec![
                suggestion("við", 0.0),
                suggestion("vit", 1.0),
                suggestion("vil", 2.0)
            ]
        );
    }

    #[test]
    fn repeated_words_are_each_reported() {
        let text = "vid og vid";
        let second = Misspelling {
            start: 7,
            end: 10,
            suggestions: vec!["við".to_string()],
        };
        let results = check(text, &[misspelling(text, "vid", &["við"]), second]);
        assert_eq!(results.len(), 3);
        assert!(!results[0].is_correct);
        assert!(results[1].is_correct);
        assert!(!results[2].is_correct);
    }

    #[test]
    fn text_without_words_has_none() {
        assert!(!has_words(""));
        assert!(!has_words("  ,. !"));
        assert!(has_words(" a "));
    }

    #[test]
    fn response_serializes_as_divvun_worker_speller_did() {
        let response = SpellerResponse {
            text: "vid".to_string(),
            results: check("vid", &[misspelling("vid", "vid", &["við"])]),
        };
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            serde_json::json!({
                "text": "vid",
                "results": [{
                    "word": "vid",
                    "is_correct": false,
                    "suggestions": [{"value": "við", "weight": 0.0}],
                }],
            })
        );
    }

    #[test]
    fn pipeline_errors_deserialize_from_its_output() {
        let error: PipelineError = serde_json::from_value(serde_json::json!({
            "form": "vid",
            "start": 9,
            "end": 12,
            "error_id": "typo",
            "title": "Skrivefeil",
            "description": "",
            "suggestions": ["við"],
        }))
        .unwrap();
        assert_eq!((error.start, error.end), (9, 12));
        assert_eq!(error.suggestions, ["við"]);
    }
}
