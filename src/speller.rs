//! The speller API of divvun-worker-speller, answered from the output of the
//! proofing bundle's speller pipeline, divvun-runtime's `spell.suggest`.

use std::num::NonZeroU64;

use divvun_runtime::bundle::Bundle;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct SpellerInput {
    pub text: String,
}

#[derive(Serialize)]
pub struct SpellerResponse {
    pub text: String,
    pub results: Vec<SpellerResult>,
}

/// A word of the text. `spell.suggest` also gives each word's `index`, which
/// the API has never had.
#[derive(Deserialize, Serialize)]
pub struct SpellerResult {
    pub word: String,
    pub is_correct: bool,
    pub suggestions: Vec<SpellerSuggestion>,
}

/// The weight is an `f32` so that it is written as divvun-worker-speller
/// wrote it: the pipeline's JSON holds it as an `f64`, which would write 10.1
/// as 10.100000381469727.
#[derive(Deserialize, Serialize)]
pub struct SpellerSuggestion {
    pub value: String,
    pub weight: f32,
}

/// How many suggestions a word gets, as divvun-worker-speller gave it. A
/// bundle's own configuration may have the search find more.
const SUGGESTIONS: usize = 10;

/// How many nodes `/speller` lets a word's suggestion search pop before it
/// settles for what it has found.
///
/// Without a cap, a single long word on a looping lexicon (such as `guolli`
/// repeated 41 times in Northern Sámi) drives the search to divvun-fst's
/// 10-million-step backstop (~850 MB and several seconds). At 1,000,000, that
/// word stays around 115 MB and half a second while keeping the best
/// suggestions intact on the heaviest lexicons.
pub const DEFAULT_SEARCH_BUDGET: NonZeroU64 = NonZeroU64::new(1_000_000).unwrap();

/// Pipeline configuration for every `spell.suggest` command of `bundle`'s
/// loaded pipeline, capping each word's suggestion search at `search_budget`.
pub fn config(bundle: &Bundle, search_budget: NonZeroU64) -> Result<serde_json::Value, String> {
    let mut commands = serde_json::Map::new();
    for (id, command) in &bundle.definition().commands {
        if command.module == "spell" && command.command == "suggest" {
            commands.insert(
                id.clone(),
                serde_json::json!({ "search_budget": search_budget.get() }),
            );
        }
    }
    if commands.is_empty() {
        return Err("the bundle has no spell.suggest command".to_string());
    }
    Ok(serde_json::Value::Object(commands))
}

/// The words in `output`, `spell.suggest`'s, each with its best suggestions.
pub fn results(output: serde_json::Value) -> serde_json::Result<Vec<SpellerResult>> {
    let mut results: Vec<SpellerResult> = serde_json::from_value(output)?;
    for result in &mut results {
        result.suggestions.truncate(SUGGESTIONS);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_response_is_written_as_divvun_worker_speller_wrote_it() {
        let output = serde_json::json!([
            {
                "index": 0,
                "word": "vid",
                "is_correct": false,
                "suggestions": [
                    { "value": "við", "weight": 10.1_f32 },
                    { "value": "vit", "weight": 21.0_f32 },
                ],
            },
            { "index": 4, "word": "12", "is_correct": true, "suggestions": [] },
        ]);
        let response = SpellerResponse {
            text: "vid 12".to_string(),
            results: results(output).unwrap(),
        };
        assert_eq!(
            serde_json::to_string(&response).unwrap(),
            concat!(
                r#"{"text":"vid 12","results":["#,
                r#"{"word":"vid","is_correct":false,"suggestions":["#,
                r#"{"value":"við","weight":10.1},{"value":"vit","weight":21.0}]},"#,
                r#"{"word":"12","is_correct":true,"suggestions":[]}]}"#,
            )
        );
    }

    #[test]
    fn a_word_gets_the_ten_best_suggestions() {
        let suggestions: Vec<_> = (0..12)
            .map(|n| serde_json::json!({ "value": format!("s{n}"), "weight": n }))
            .collect();
        let output = serde_json::json!([
            { "index": 0, "word": "a", "is_correct": true, "suggestions": suggestions },
            { "index": 2, "word": "b", "is_correct": false, "suggestions": suggestions[..3] },
        ]);
        let values: Vec<Vec<String>> = (results(output).unwrap().into_iter())
            .map(|r| r.suggestions.into_iter().map(|s| s.value).collect())
            .collect();
        assert_eq!(
            values[0],
            (0..10).map(|n| format!("s{n}")).collect::<Vec<_>>()
        );
        assert_eq!(values[1], ["s0", "s1", "s2"]);
    }
}
