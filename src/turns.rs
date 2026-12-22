//! Gives each run of the pipeline its turn.
//!
//! The bundle's tokenizer, `blanktag`, `vislcg3` and `mwesplit` have a thread
//! each, which every request shares. A request sends its text there, and then
//! takes the next answer that comes, whoever's it is. So two requests at once
//! can take each other's. And one that is dropped before it takes its answer
//! leaves it for the next request, which leaves its own for the one after, and
//! so on until the worker restarts.
//!
//! `cgspell` and `suggest` have no such thread. A run gives up its turn while it
//! is in those, for `cgspell` can search for suggestions for minutes on end.
//!
//! divvun-runtime gives each request a channel of its own from 495fed8 on,
//! which this worker cannot have for as long as it serves bundles whose
//! grammars that runtime refuses.

use std::sync::Arc;

use divvun_runtime::{
    ast::{Command, InputValue, PipelineDefinition},
    bundle::Bundle,
    modules::{PipelineValue, TapFn, TapOutput},
};
use futures_util::StreamExt;
use tokio::sync::{Mutex, MutexGuard};

/// Held by the one run that may be in a command with a shared thread. Runs take
/// it in the order they ask for it.
static TURN: Mutex<()> = Mutex::const_new(());

/// What a run has of [`TURN`]: all or nothing.
#[derive(Clone, Default)]
struct Turn(Arc<std::sync::Mutex<Option<MutexGuard<'static, ()>>>>);

impl Turn {
    async fn take(&self) {
        if self.0.lock().unwrap().is_none() {
            let turn = TURN.lock().await;
            *self.0.lock().unwrap() = Some(turn);
        }
    }

    fn give_up(&self) {
        self.0.lock().unwrap().take();
    }
}

/// Runs the bundle's pipeline over `text`, in its turn.
///
/// Dropping the future before its turn runs nothing. After that the run goes on
/// to its end all the same, so that every answer is taken. Fails with what went
/// wrong.
pub async fn run(
    bundle: &Arc<Bundle>,
    config: serde_json::Value,
    text: String,
) -> Result<PipelineValue, String> {
    let turn = Turn::default();
    turn.take().await;
    let bundle = Arc::clone(bundle);
    let run = tokio::spawn(async move {
        let output = run_now(&bundle, config, text, &turn).await;
        turn.give_up();
        output
    });
    run.await
        .unwrap_or_else(|e| Err(format!("the run ended early: {e:?}")))
}

async fn run_now(
    bundle: &Bundle,
    config: serde_json::Value,
    text: String,
    turn: &Turn,
) -> Result<PipelineValue, String> {
    tracing::debug!("process: config={config}");
    tracing::debug!("process: creating pipeline");
    let tap = between_commands(bundle.definition(), turn.clone());
    let pipeline = bundle.create_with_tap(config, tap).await;
    let mut pipeline = pipeline.map_err(|e| format!("could not create the pipeline: {e:?}"))?;

    tracing::debug!("process: pipeline created, forwarding input");
    let mut stream = pipeline.forward(PipelineValue::String(text)).await;

    tracing::debug!("process: awaiting stream.next()");
    match stream.next().await {
        Some(Ok(output)) => {
            tracing::debug!("process: got pipeline output");
            Ok(output)
        }
        Some(Err(e)) => Err(format!("the pipeline failed: {e:?}")),
        None => Err("the pipeline gave no output".to_string()),
    }
}

/// What the pipeline waits for each time a command is done, before the next one
/// has its output: gives up `turn` when that has no shared thread, and otherwise
/// takes it, if it was given up.
fn between_commands(pipeline: &PipelineDefinition, turn: Turn) -> Arc<TapFn> {
    let before_shared = before_shared(pipeline);
    Arc::new(move |command, _, _| {
        let turn = turn.clone();
        let shared_next = before_shared.iter().any(|key| key == command);
        Box::pin(async move {
            match shared_next {
                true => turn.take().await,
                false => turn.give_up(),
            }
            TapOutput::Continue
        })
    })
}

/// The commands whose output goes to a command with a shared thread, or all of
/// them in a pipeline that is not a chain, where two commands can run at once.
fn before_shared(pipeline: &PipelineDefinition) -> Vec<String> {
    let mut inputs = Vec::new();
    for command in pipeline.commands.values() {
        match &command.input {
            InputValue::Single(input) => inputs.push((&input.r#ref, command)),
            InputValue::Multiple(_) => return pipeline.commands.keys().cloned().collect(),
        }
    }
    let chain =
        (inputs.iter()).all(|(input, _)| inputs.iter().filter(|(i, _)| i == input).count() == 1);
    if !chain {
        return pipeline.commands.keys().cloned().collect();
    }
    let shared = inputs
        .into_iter()
        .filter(|(_, command)| !has_no_thread(command));
    shared.map(|(input, _)| input.clone()).collect()
}

/// Whether requests can be in `command` at once. Any it does not know, it takes
/// for one with a shared thread.
fn has_no_thread(command: &Command) -> bool {
    matches!(
        (&*command.module, &*command.command),
        ("divvun", "cgspell" | "suggest")
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    /// A bundle of two of the commands that all requests share, which give a CG
    /// stream back as it is.
    pub async fn bundle(name: &str) -> Arc<Bundle> {
        let dir = std::env::temp_dir().join(format!("turns-{}-{name}", std::process::id()));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        let grammar = "DELIMITERS = \"<.>\" ;\nADD (Seen) TARGET (Never) ;\n";
        std::fs::write(dir.join("assets/grammar.cg3"), grammar).unwrap();
        let command = |command: &str, args: serde_json::Value, input: &str| {
            json!({
                "module": "cg3", "command": command, "args": args,
                "input": { "ref": input }, "returns": "string",
            })
        };
        let grammar = json!({ "model_path": { "type": "path", "value": "grammar.cg3" } });
        let pipeline = json!({
            "entry": { "value_type": "string" },
            "output": { "ref": "split" },
            "commands": {
                "rules": command("vislcg3", grammar, "#/entry"),
                "split": command("mwesplit", json!({}), "rules"),
            },
        });
        std::fs::write(dir.join("pipeline.json"), pipeline.to_string()).unwrap();
        let bundle = Bundle::from_path(&dir).await;
        std::fs::remove_dir_all(&dir).unwrap();
        Arc::new(bundle.unwrap())
    }

    /// The CG stream of a text that says `word` `length` times.
    pub fn stream(word: &str, length: usize) -> String {
        format!("\"<{word}>\"\n\t\"{word}\" N\n").repeat(length)
    }

    async fn answer(bundle: &Arc<Bundle>, text: &str) -> String {
        match run(bundle, json!({}), text.to_string()).await {
            Ok(PipelineValue::String(answer)) => answer,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_run_has_its_turn_wherever_a_thread_is_shared() {
        let pipeline = |commands: &[(&str, &str, &str, &str)]| -> PipelineDefinition {
            let command = |(key, module, command, input): &(&str, &str, &str, &str)| {
                let command = json!({
                    "module": module, "command": command, "args": {},
                    "input": { "ref": input }, "returns": "string",
                });
                (key.to_string(), command)
            };
            let commands: serde_json::Map<_, _> = commands.iter().map(command).collect();
            serde_json::from_value(json!({
                "entry": { "value_type": "string" }, "output": { "ref": "report" },
                "commands": commands,
            }))
            .unwrap()
        };
        let chain = [
            ("tokens", "hfst", "tokenize", "#/entry"),
            ("blanks", "divvun", "blanktag", "tokens"),
            ("speller", "divvun", "cgspell", "blanks"),
            ("rules", "cg3", "vislcg3", "speller"),
            ("report", "divvun", "suggest", "rules"),
        ];
        assert_eq!(
            before_shared(&pipeline(&chain)),
            ["#/entry", "tokens", "speller"]
        );

        let unknown = [
            ("tokens", "hfst", "tokenize", "#/entry"),
            ("report", "x", "y", "tokens"),
        ];
        assert_eq!(before_shared(&pipeline(&unknown)), ["#/entry", "tokens"]);

        let mut fork = chain.to_vec();
        fork.push(("more", "cg3", "vislcg3", "blanks"));
        assert_eq!(before_shared(&pipeline(&fork)).len(), 6);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn each_request_gets_its_own_answer() {
        let bundle = bundle("own").await;
        let mut requests = Vec::new();
        for n in 0..2000 {
            let text = stream(&format!("word{n}"), 1 + n % 7);
            let alone = answer(&bundle, &text).await;
            assert!(alone.contains(&format!("\"<word{n}>\"")), "{alone}");
            requests.push((text, alone));
        }
        let mut tasks = tokio::task::JoinSet::new();
        for client in 0..16 {
            let (bundle, requests) = (Arc::clone(&bundle), requests.clone());
            tasks.spawn(async move {
                let mut others = 0;
                for _ in 0..10 {
                    for (text, alone) in requests.iter().skip(client).step_by(16) {
                        others += usize::from(answer(&bundle, text).await != *alone);
                    }
                }
                others
            });
        }
        let others: usize = tasks.join_all().await.into_iter().sum();
        assert_eq!(others, 0, "answers that were another request's");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_dropped_request_leaves_no_answer_for_the_next() {
        let bundle = bundle("dropped").await;
        let short: Vec<String> = (0..5).map(|n| stream(&format!("word{n}"), 1)).collect();
        let mut alone = Vec::new();
        for text in &short {
            alone.push(answer(&bundle, text).await);
        }
        let long = stream("gone", 20_000);
        let dropped = tokio::time::timeout(Duration::from_millis(20), answer(&bundle, &long));
        assert!(
            dropped.await.is_err(),
            "it was answered before it was dropped"
        );
        for (text, alone) in short.iter().zip(&alone) {
            let answer = answer(&bundle, text).await;
            assert!(
                answer == *alone,
                "{} bytes, not {}",
                answer.len(),
                alone.len()
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_request_dropped_before_its_turn_leaves_nothing_behind() {
        let bundle = bundle("waiting").await;
        let turn = TURN.lock().await;
        let waiting = tokio::time::timeout(Duration::from_millis(20), answer(&bundle, "\n"));
        assert!(waiting.await.is_err());
        drop(turn);
        let text = stream("next", 1);
        assert!(answer(&bundle, &text).await.contains("\"<next>\""));
    }
}
