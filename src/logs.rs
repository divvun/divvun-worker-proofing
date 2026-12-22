//! What the worker logs: nothing of a text it checks, unless that fails.

use std::str::FromStr;

use tracing::{Level, Subscriber};
use tracing_subscriber::{
    filter::{LevelFilter, Targets, filter_fn},
    fmt::MakeWriter,
    prelude::*,
};

/// The crates and modules that work on the texts, and quote them at lower
/// levels than an error whatever comes of the request.
const TEXT_HANDLERS: [&str; 4] = ["divvun_runtime::modules", "cg3", "hfst", "divvun_fst"];

/// The modules that log the error that a run then fails with, which the worker
/// logs once itself, along with the text.
const REPEATED: [&str; 2] = ["divvun_runtime::ast", "divvun_runtime::modules"];

/// How much of a text that could not be checked is logged.
const EXCERPT: usize = 1000;

/// Logs what `RUST_LOG` says, or else from `info` up, less what may quote a
/// text. No `RUST_LOG` brings that back.
pub fn init() {
    let targets = match std::env::var("RUST_LOG") {
        Ok(var) => Targets::from_str(&var).unwrap_or_else(|e| {
            eprintln!("Ignoring RUST_LOG={var:?}: {e}");
            Targets::new().with_default(LevelFilter::INFO)
        }),
        Err(_) => Targets::new().with_default(LevelFilter::INFO),
    };
    subscriber(targets, std::io::stdout).init();
    // The message of a panic can quote a text, whether or not anyone still
    // waits for it to be checked.
    std::panic::set_hook(Box::new(|panic| match panic.location() {
        Some(location) => tracing::error!("A thread panicked at {location}"),
        None => tracing::error!("A thread panicked"),
    }));
}

fn subscriber(
    targets: Targets,
    writer: impl for<'a> MakeWriter<'a> + Send + Sync + 'static,
) -> impl Subscriber + Send + Sync {
    let lines = tracing_subscriber::fmt()
        .with_max_level(LevelFilter::TRACE)
        .with_writer(writer);
    let texts = filter_fn(|meta| keeps(meta.target(), meta.level()));
    lines.finish().with(targets).with(texts)
}

fn keeps(target: &str, level: &Level) -> bool {
    if *level == Level::ERROR {
        return !REPEATED.contains(&target);
    }
    !TEXT_HANDLERS.iter().any(|module| {
        let rest = target.strip_prefix(module);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

/// The start of `text`, on one line, and how much of it there is.
pub fn excerpt(text: &str) -> String {
    let length = text.chars().count();
    let start: String = text.chars().take(EXCERPT).collect();
    match length > EXCERPT {
        true => format!("the first {EXCERPT} of {length} characters, {start:?}"),
        false => format!("{start:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        TimeLimit,
        tests::{
            LONG, api, fragile_grammar, grammar, grammar_that_fails, post, speller_of_cat, stream,
        },
    };
    use std::{io::Write, sync::Mutex, time::Duration};

    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Keeps in [`LOG`] the errors, and the lines that quote the test's texts.
    struct Log;

    impl Write for Log {
        fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
            let text = str::from_utf8(line).unwrap();
            if text.contains("vuolga") || text.contains("ERROR") {
                LOG.lock().unwrap().push(text.to_string());
            }
            Ok(line.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The pipelines run on threads of their own, so every test's lines go to
    /// this one's log. Only this one's texts say `vuolga`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_is_logged_once_and_only_if_it_fails() {
        let everything = Targets::new().with_default(LevelFilter::TRACE);
        subscriber(everything, || Log).init();
        let quoted = || {
            let log = LOG.lock().unwrap();
            let lines = log.iter().filter(|line| line.contains("vuolga"));
            lines.cloned().collect::<Vec<_>>()
        };

        let speller = speller_of_cat().await;
        let client = api(grammar().await, speller.clone(), LONG);
        for (api, text) in [
            ("/speller", "vuolga".to_string()),
            ("/grammar", stream("vuolga", "N &typo", 2)),
        ] {
            let (status, answer) = post(&client, api, &text).await;
            assert!(status.is_success() && answer.contains("vuolga"), "{answer}");
        }
        assert_eq!(quoted(), [""; 0]);

        let impatient = TimeLimit(Duration::ZERO);
        let impatient = api(grammar().await, speller.clone(), impatient);
        let failing = api(grammar_that_fails().await, speller.clone(), LONG);
        let fragile = api(fragile_grammar().await, speller, LONG);
        let (words, text) = ("vuolga ".repeat(1000), stream("vuolga", "N", 1000));
        let (fails, panics) = (stream("vuolga", "Fail", 1), stream("vuolga", "Panic", 1));
        let (late, empty) = ("was not checked within 0ns", "gave none of the text back");
        let error = "Could not convert input to string";
        for (client, api, text, reason) in [
            (&impatient, "/speller", &words, late),
            (&impatient, "/grammar", &text, late),
            (&client, "/grammar", &fails, empty),
            (&failing, "/grammar", &text, error),
            (&fragile, "/grammar", &panics, "is no longer running"),
        ] {
            let before = quoted().len();
            assert!(post(client, api, text).await.0.is_server_error());
            let lines = quoted();
            assert_eq!(lines.len(), before + 1, "{lines:#?}");
            let line = &lines[before];
            assert!(line.contains("ERROR") && line.contains(api), "{line}");
            assert!(line.contains(reason), "{line}");
        }
        let log = LOG.lock().unwrap().concat();
        assert!(!log.contains("forward error"), "{log}");
        assert!(!log.contains("pipeline: input"), "{log}");
    }

    #[test]
    fn only_errors_come_from_what_works_on_texts() {
        for (target, level, kept) in [
            (
                "divvun_runtime::modules::divvun::suggest",
                Level::DEBUG,
                false,
            ),
            (
                "divvun_runtime::modules::divvun::suggest",
                Level::WARN,
                false,
            ),
            (
                "divvun_runtime::modules::divvun::cgspell",
                Level::DEBUG,
                false,
            ),
            ("divvun_runtime::modules::cg3::run", Level::ERROR, true),
            ("divvun_runtime::modules", Level::DEBUG, false),
            ("divvun_runtime::modules", Level::ERROR, false),
            ("divvun_runtime::ast", Level::DEBUG, true),
            ("divvun_runtime::ast", Level::ERROR, false),
            ("divvun_fst::speller::worker", Level::WARN, false),
            ("cg3::fst_applicator", Level::WARN, false),
            ("hfst", Level::TRACE, false),
            ("hfst_other", Level::INFO, true),
            ("divvun_worker_proofing", Level::DEBUG, true),
        ] {
            assert_eq!(keeps(target, &level), kept, "{target} at {level}");
        }
    }

    #[test]
    fn an_excerpt_is_one_line_of_at_most_a_thousand_characters() {
        assert_eq!(excerpt("Mun\nlean"), r#""Mun\nlean""#);
        assert_eq!(
            excerpt(&"á".repeat(1000)),
            format!("{:?}", "á".repeat(1000))
        );
        let cut = excerpt(&"á".repeat(1001));
        let start = "á".repeat(1000);
        assert_eq!(cut, format!("the first 1000 of 1001 characters, {start:?}"));
    }
}
