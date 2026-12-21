//! The speller API of divvun-worker-speller, answered from the output of the
//! proofing bundle's speller pipeline, divvun-runtime's `spell.suggest`.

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

/// The words in `output`, `spell.suggest`'s, each with its best suggestions.
pub fn results(output: serde_json::Value) -> serde_json::Result<Vec<SpellerResult>> {
    let mut results: Vec<SpellerResult> = serde_json::from_value(output)?;
    for result in &mut results {
        result.suggestions.truncate(SUGGESTIONS);
    }
    Ok(results)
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
