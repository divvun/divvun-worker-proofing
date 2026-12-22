//! Keeps very long words out of the grammar checker.
//!
//! The tokenizer recurses into a word, so 2000 digits in a row overflow its
//! stack and end the process, and the time it takes can grow with the cube of
//! a word's length, while every other request waits: 20 000 letters hold the
//! Greenlandic worker up for minutes. So a run of more than
//! [`MAX_WORD_LENGTH`] characters without whitespace, which is no word, is left
//! unchecked, and the text on either side of it is checked as if a sentence
//! ended there.
//!
//! This is the rule of `hfst.tokenize` in divvun-runtime from 35c2427 on
//! (`drt:req:hfst.tokenize.max-word-length` in its specification). This worker
//! applies it because it cannot have that runtime, which refuses the grammars
//! in the bundles it serves.

use std::future::Future;

use serde_json::Value;

/// A character is a code point, so a letter with a combining mark is two.
pub const MAX_WORD_LENGTH: usize = 250;

/// The parts of `text` to check and where they start, or `None` when it has no
/// word that is too long.
///
/// They have no whitespace at their ends, as no text the worker checks has:
/// Lule Sámi's tokenizer takes a space that ends its input for part of a word.
pub fn parts(text: &str) -> Option<Vec<(usize, &str)>> {
    let mut parts = Vec::new();
    let (mut part_from, mut at, mut any_long) = (0, 0, false);
    for piece in text.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end_matches(char::is_whitespace);
        if word.chars().nth(MAX_WORD_LENGTH).is_some() {
            parts.push((part_from, &text[part_from..at]));
            part_from = at + word.len();
            any_long = true;
        }
        at += piece.len();
    }
    parts.push((part_from, &text[part_from..]));
    for (from, part) in &mut parts {
        *from += part.len() - part.trim_start().len();
        *part = part.trim();
    }
    parts.retain(|(_, part)| !part.is_empty());
    any_long.then_some(parts)
}

/// Checks each of the `parts` of `text` with `check`, and gives their errors
/// with positions in `text`, in UTF-16 code units if `utf16`, else in bytes.
///
/// `check` gives the text it checked and its errors, with positions in bytes of
/// that text.
pub async fn check_parts<E, F>(
    text: &str,
    parts: Vec<(usize, &str)>,
    utf16: bool,
    mut check: impl FnMut(String) -> F,
) -> Result<Vec<Value>, E>
where
    F: Future<Output = Result<(String, Vec<Value>), E>>,
{
    let mut all = Vec::new();
    let (mut counted, mut units) = (0, 0);
    for (from, part) in parts {
        let (checked, errors) = check(part.to_string()).await?;
        units += text[counted..from].encode_utf16().count();
        counted = from;
        if errors.is_empty() {
            continue;
        }
        let (before, found) = (all.len(), errors.len());
        let places = align(part, &checked).unwrap_or_default();
        for mut error in errors {
            let Some((start, end)) = place(&error, part, &places) else {
                continue;
            };
            let position = |at: usize| match utf16 {
                true => units + part[..at].encode_utf16().count(),
                false => from + at,
            };
            error["form"] = part[start..end].into();
            error["start"] = position(start).into();
            error["end"] = position(end).into();
            all.push(error);
        }
        let placed = all.len() - before;
        if placed < found {
            tracing::warn!("placed {placed} of the {found} errors beside a long word");
        }
    }
    Ok(all)
}

/// Where `error` is in `part`, if it is sure.
fn place(error: &Value, part: &str, places: &[(usize, usize)]) -> Option<(usize, usize)> {
    let at = |name: &str| places.get(usize::try_from(error[name].as_u64()?).ok()?);
    let (start, end) = (at("start")?.0, at("end")?.1);
    let (there, form) = (part.get(start..end)?, error["form"].as_str()?);
    // Letters are matched to letters, but one full stop may be taken for
    // another.
    (there == form || form.contains(is_letter)).then_some((start, end))
}

/// Whether `checked` can be the runtime's copy of `text`: whether its letters
/// stand in a row in `text`, and all else in it between them. That tells the
/// copies of two sentences apart, but not of two texts of a word or two.
pub fn is_copy(text: &str, checked: &str) -> bool {
    checked.is_empty() || align(text, checked).is_some()
}

/// For each byte of `checked`, the runtime's copy of `part`, where the
/// character there starts in `part`, and where the one before it ends.
///
/// The copy is not exact. It lacks what the tokenizer does not know at either
/// end of the text, words too, and within it some characters that are not
/// letters, such as the number of a Kven `8.`. A carriage return comes back as
/// `r`, a backslash as several, some letters with a combining mark as one
/// character, and a no-break space in a number as a space. `None` when it
/// differs in any other way.
fn align(part: &str, checked: &str) -> Option<Vec<(usize, usize)>> {
    let own: Vec<(usize, char)> = part.char_indices().collect();
    let copy: Vec<char> = checked.chars().collect();
    // Looking ahead places what follows a lost number, but goes wrong in a long
    // row of full stops with something lost in it. Taking each character where
    // it first comes finds every copy.
    align_by(LOOK_AHEAD, part, checked.len(), &own, &copy)
        .or_else(|| align_by(1, part, checked.len(), &own, &copy))
}

/// [`align`], looking up to `look_ahead` characters ahead.
fn align_by(
    look_ahead: usize,
    part: &str,
    checked_len: usize,
    own: &[(usize, char)],
    copy: &[char],
) -> Option<Vec<(usize, usize)>> {
    // Bounds the work on a text that repeats itself.
    let mut steps = 100 * (own.len() + 1);
    let mut places = Vec::new();
    let mut first = None;
    for from in 0..own.len() {
        let own = &own[from..];
        if !align_from(look_ahead, own, part.len(), copy, &mut places, &mut steps) {
            continue;
        }
        // A word is known to the tokenizer wherever it stands by itself, so the
        // copy starts at the first place where it does not break one up.
        let (start, end) = (places[0].0, places[checked_len].1);
        let before = part[..start].chars().next_back();
        let after = part[end..].chars().next();
        if [before, after].iter().flatten().all(|c| c.is_whitespace()) {
            return Some(places);
        }
        first.get_or_insert_with(|| places.clone());
    }
    first
}

/// Fills `places` as [`align`] gives them, for a copy that starts at `own`, the
/// rest of a text of `len` bytes, less what is not a letter there. Says whether
/// it does.
fn align_from(
    look_ahead: usize,
    own: &[(usize, char)],
    len: usize,
    copy: &[char],
    places: &mut Vec<(usize, usize)>,
    steps: &mut usize,
) -> bool {
    places.clear();
    let offset = |at: usize| own.get(at).map_or(len, |(offset, _)| *offset);
    let (mut at, mut end) = (0, offset(0));
    for (i, &c) in copy.iter().enumerate() {
        let start = if doubled(own, at, c) {
            offset(at)
        } else {
            let mut best = (0, at);
            for next in at..own.len() {
                if *steps == 0 {
                    return false;
                }
                *steps -= 1;
                let agree = agreement(look_ahead, &own[next..], &copy[i..]);
                if agree > best.0 {
                    best = (agree, next);
                }
                if agree == look_ahead || is_letter(own[next].1) {
                    break;
                }
            }
            if best.0 == 0 {
                return false;
            }
            at = best.1 + taken(&own[best.1..], c);
            offset(best.1)
        };
        places.extend(std::iter::repeat_n((start, end), c.len_utf8()));
        end = offset(at);
    }
    places.push((end, end));
    true
}

const LOOK_AHEAD: usize = 8;

/// Whether the runtime always gives `c` back within a text. It loses combining
/// marks of any script, many of which Rust counts as alphabetic, so only the
/// letters of the scripts the languages here are written in will do: Latin and,
/// around it, Greek and Cyrillic.
fn is_letter(c: char) -> bool {
    let known = matches!(c, 'A'..='\u{2ff}' | '\u{370}'..='\u{52f}' | '\u{1e00}'..='\u{1fff}');
    known && c.is_alphabetic()
}

/// How many characters of `copy` are the same as those of `own` from their start
/// on, up to `most`. The end of the copy is like the end of a word.
fn agreement(most: usize, own: &[(usize, char)], copy: &[char]) -> usize {
    let mut at = 0;
    for n in 0..most {
        let Some(&c) = copy.get(n) else {
            let word_ends = own.get(at).is_none_or(|(_, own)| own.is_whitespace());
            return n + usize::from(word_ends);
        };
        match taken(&own[at..], c) {
            0 if doubled(own, at, c) => {}
            0 => return n,
            taken => at += taken,
        }
    }
    most
}

/// Whether `c` is one more of the backslash just before `own[at]`.
fn doubled(own: &[(usize, char)], at: usize, c: char) -> bool {
    c == '\\' && at > 0 && own[at - 1].1 == c && own.get(at).is_none_or(|own| own.1 != c)
}

/// How many characters at the start of `own` the runtime writes as `c`, none if
/// it writes them otherwise. It writes some letters and their combining mark as
/// one character.
fn taken(own: &[(usize, char)], c: char) -> usize {
    match own {
        [(_, own), ..] if *own == c || (*own, c) == ('\r', 'r') => 1,
        [(_, own), ..] if own.is_whitespace() && c.is_whitespace() => 1,
        [(_, own), (_, '\u{300}'..='\u{36f}'), ..]
            if own.is_alphabetic() && c.is_alphabetic() && !c.is_ascii() =>
        {
            2
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `length` characters, those of `pattern` over and over.
    fn word(pattern: &str, length: usize) -> String {
        pattern.chars().cycle().take(length).collect()
    }

    /// The errors a checker finds that takes every `vid` for one, and gives
    /// each part back without the whitespace at its ends, as the runtime does.
    async fn check(part: String) -> Result<(String, Vec<Value>), ()> {
        assert!(parts(&part).is_none(), "a long word was checked");
        let checked = part.trim().to_string();
        let found = checked.match_indices("vid");
        let errors = found.map(|(at, form)| {
            json!({ "form": form, "start": at, "end": at + form.len(), "error_id": "typo" })
        });
        let errors = errors.collect();
        Ok((checked, errors))
    }

    /// What is in `text` at the positions of the errors in it, each checked to
    /// be the error's form.
    async fn found(text: &str) -> Vec<(u64, u64)> {
        let split = parts(text).expect("the text has a long word");
        let bytes = check_parts(text, split.clone(), false, check)
            .await
            .unwrap();
        let units = check_parts(text, split, true, check).await.unwrap();
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let range = |error: &Value| {
            (
                error["start"].as_u64().unwrap(),
                error["end"].as_u64().unwrap(),
            )
        };
        for (in_bytes, in_units) in bytes.iter().zip(&units) {
            let (start, end) = range(in_bytes);
            assert_eq!(&text[start as usize..end as usize], "vid");
            assert_eq!(in_bytes["form"], "vid");
            let (start, end) = range(in_units);
            let there = &utf16[start as usize..end as usize];
            assert_eq!(String::from_utf16(there).unwrap(), "vid");
        }
        assert_eq!(bytes.len(), units.len());
        bytes.iter().map(range).collect()
    }

    #[test]
    fn a_word_is_too_long_from_251_characters() {
        // One byte each, two, a letter and its combining mark, and four bytes.
        for pattern in ["x", "á", "a\u{301}", "\u{1f600}", "7f-"] {
            for (length, too_long) in [(249, false), (250, false), (251, true), (9000, true)] {
                let word = word(pattern, length);
                assert_eq!(word.chars().count(), length);
                for text in [word.clone(), format!("vid {word}\nvid")] {
                    assert_eq!(parts(&text).is_some(), too_long, "{length} of {pattern}");
                }
            }
        }
        // Punctuation is part of the word it touches, and any whitespace ends it.
        assert!(parts(&format!("({})", word("x", 249))).is_some());
        for space in [" ", "\n", "\r\n", "\t", "\u{a0}", "\u{2028}"] {
            let text = [word("x", 250), word("x", 250)].join(space);
            assert!(parts(&text).is_none(), "{space:?}");
            let text = format!("vid{space}{}{space}{space}ja{space}", word("x", 251));
            let at = 3 + 251 + 3 * space.len();
            assert_eq!(parts(&text), Some(vec![(0, "vid"), (at, "ja")]));
        }
    }

    #[tokio::test]
    async fn errors_are_placed_around_long_words() {
        for pattern in ["x", "vid", "á", "a\u{301}", "\u{1f600}", "ᓀ\\["] {
            let long = word(pattern, 251);
            let n = long.len() as u64;
            assert_eq!(found(&format!("vid {long}")).await, [(0, 3)]);
            assert_eq!(found(&format!("{long}  vid")).await, [(n + 2, n + 5)]);
            let text = format!("á vid,\n{long}\r\n \u{1f600} vid {long} {long}\u{a0}á vid vid");
            let second = 8 + n + 8;
            let third = second + 4 + n + 1 + n + 5;
            let want = [3, second, third, third + 4].map(|at| (at, at + 3));
            assert_eq!(found(&text).await, want, "{text:?}");
        }
    }

    #[tokio::test]
    async fn a_text_of_nothing_but_long_words_is_not_checked() {
        let long = word("á", 5000);
        for text in [long.clone(), format!("{long}\n \t{long}")] {
            let split = parts(&text).unwrap();
            assert!(split.is_empty());
            let never = |_| async { Err::<(String, Vec<Value>), _>("checked") };
            assert_eq!(check_parts(&text, split, true, never).await, Ok(vec![]));
        }
    }

    /// Each copy is one the runtime gave of such a part, and `vid` in it is
    /// placed where the part has it.
    #[test]
    fn a_word_is_found_in_a_copy_that_is_not_exact() {
        for (part, checked, at) in [
            (" vid ", "vid", 1),
            ("\u{f0b7}\u{f020}Gulahallama vid ja", "vid ja", 18),
            ("ja vid \u{4e2d}\u{6587}", "ja vid", 3),
            ("ja\r\nvid ja", "ja\r\nvid ja", 4),
            ("ja\r\nvid", "jarvid", 4),
            ("ja\rvid", "jarvid", 3),
            ("C:\\ja vid", "C:\\\\ja vid", 6),
            ("\\\\ vid", "\\\\\\\\ vid", 3),
            ("ja\0 vid", "ja vid", 4),
            ("ja [\u{301}] vid", "ja [] vid", 8),
            ("ja [x] vid", "ja x vid", 7),
            ("8. vid 9. ja", ". vid . ja", 3),
            ("klo 18.00-20.00. vid", "klo -. vid", 17),
            ("a\u{308}\u{301} Seiddmie\u{2b9}rr : vid 75", ": vid 75", 21),
            ("vi vid", "vid", 3),
            ("Joensen\u{301} vid", "Joense\u{144} vid", 10),
            ("10\u{a0}000 vid", "10 000 vid", 8),
            ("vid .........\u{308}..", "vid ...........", 0),
            ("ja\u{20ac}\\ \\\\vid", "\\\\ \\\\\\\\vid", 9),
            // Not the first, which the tokenizer would not have left off if it
            // were a word by itself.
            ("vid\u{20ac} vid", "vid", 7),
            ("vid \u{20ac}vid", "vid", 0),
        ] {
            let places = align(part, checked).unwrap_or_else(|| panic!("{part:?}"));
            let start = checked.find("vid").unwrap();
            let place = (places[start].0, places[start + 3].1);
            assert_eq!(place, (at, at + 3), "{part:?}");
            assert_eq!(&part[place.0..place.1], "vid");
        }
    }

    #[test]
    fn an_error_ends_where_its_last_character_does() {
        let part = "vid klo 18.00-20.00. ja";
        let places = align(part, "vid klo -. ja").unwrap();
        let error = |start: usize, form: &str| json!({ "form": form, "start": start, "end": start + form.len() });
        let there = |error| place(&error, part, &places).map(|(start, end)| &part[start..end]);
        assert_eq!(there(error(4, "klo -.")), Some("klo 18.00-20.00."));
        assert_eq!(there(error(9, ".")), Some("."));
        assert_eq!(there(error(8, "-.")), None);
        assert_eq!(there(error(11, "ja")), Some("ja"));
    }

    #[test]
    fn a_copy_of_another_text_is_none_of_this_one() {
        let text = "Mun lean boahtán ruoktot, 8. beaivve";
        for (checked, copy) in [
            (text, true),
            ("lean boahtán ruoktot, . beaivve", true),
            ("Mun lea boahtán ruoktot, 8. beaivve", false),
            ("", true),
            ("Mun lean boahtán ruoktot, . beaivve ja", false),
            ("Mun lean vuolgán ruoktot", false),
            ("Son ii leat boahtán", false),
        ] {
            assert_eq!(is_copy(text, checked), copy, "{checked:?}");
        }
        assert!(is_copy(
            "Mun \u{939}\u{93f}\u{928} lean",
            "Mun \u{939}\u{928} lean"
        ));
        assert!(is_copy("", ""));
        assert!(!is_copy("", "Mun lean"));
    }

    #[tokio::test]
    async fn an_error_in_another_text_is_left_out() {
        let text = format!("ja vid {}", word("x", 251));
        let other = |_| async { Ok::<_, ()>(check("na vid".to_string()).await?) };
        let errors = check_parts(&text, parts(&text).unwrap(), true, other).await;
        assert_eq!(errors, Ok(vec![]));
    }

    #[test]
    fn a_text_that_repeats_itself_is_not_searched_for_long() {
        let part = "\u{20ac}a ".repeat(100_000);
        let checked = "a ".repeat(60_000) + "b";
        let started = std::time::Instant::now();
        assert!(align(&part, &checked).is_none());
        assert!(started.elapsed().as_secs() < 5);
    }
}
