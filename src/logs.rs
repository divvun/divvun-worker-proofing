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
    let quotes = TEXT_HANDLERS.iter().any(|module| {
        let rest = target.strip_prefix(module);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    });
    !quotes || *level == Level::ERROR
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
    use std::{
        fs::File,
        io::{Read, Seek},
        sync::Arc,
    };

    /// A file that is gone once it is closed.
    fn tempfile() -> File {
        let path = std::env::temp_dir().join(format!("logs-{}", std::process::id()));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path);
        std::fs::remove_file(path).unwrap();
        file.unwrap()
    }

    fn read(mut log: &File) -> String {
        let mut lines = String::new();
        log.rewind().unwrap();
        log.read_to_string(&mut lines).unwrap();
        lines
    }

    /// A run whose pipeline works, and then one whose answer is not a report.
    #[tokio::test]
    async fn a_text_is_logged_once_and_only_if_it_fails() {
        let bundle = crate::turns::tests::bundle("logs").await;
        let log = tempfile();
        let everything = Targets::new().with_default(LevelFilter::TRACE);
        let guard = subscriber(everything, Arc::new(log.try_clone().unwrap())).set_default();
        let text = crate::turns::tests::stream("vuolga", 1);
        crate::turns::run(&bundle, serde_json::json!({}), text.clone())
            .await
            .unwrap();
        let after_success = read(&log);
        let failed = crate::run_pipeline(&bundle, serde_json::json!({}), &text).await;
        drop(guard);
        assert!(failed.is_err());
        assert!(!after_success.contains("vuolga"), "{after_success}");
        let after_failure = read(&log);
        let lines: Vec<&str> = after_failure
            .lines()
            .filter(|l| l.contains("vuolga"))
            .collect();
        assert_eq!(lines.len(), 1, "{after_failure}");
        assert!(lines[0].contains("ERROR"), "{}", lines[0]);
        assert!(
            lines[0].contains("did not answer with a JSON object"),
            "{}",
            lines[0]
        );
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
            ("divvun_runtime::modules", Level::ERROR, true),
            ("divvun_runtime::ast", Level::DEBUG, true),
            ("divvun_fst::speller::worker", Level::WARN, false),
            ("cg3::fst_applicator", Level::WARN, false),
            ("hfst", Level::TRACE, false),
            ("hfst_other", Level::INFO, true),
            ("divvun_worker_grammar", Level::DEBUG, true),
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
