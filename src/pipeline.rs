//! One pipeline of the proofing bundle, run on threads of its own.

use std::{path::Path, sync::Arc};

use divvun_runtime::{bundle::Bundle, modules::PipelineValue};
use futures_util::StreamExt;
use poem::http::StatusCode;
use tokio::{runtime::Runtime, task::JoinSet};

/// A pipeline of the bundle, and the threads it runs on.
///
/// A search for suggestions can take seconds, and hundreds of megabytes that
/// its thread needs until it ends. `spell.suggest` and `divvun.cgspell` search
/// on the blocking threads of the tokio runtime they run in, so a runtime with
/// a set number of those bounds how many searches run at once, even while one
/// whose client has left finishes its last word. What is over that waits its
/// turn. The threads are the pipeline's own, so nothing it does holds up
/// `/health` or the other API.
pub struct Pipeline {
    pub bundle: Bundle,
    runtime: Option<Runtime>,
}

impl Pipeline {
    /// Loads the pipeline `name` of the bundle at `path`, or its default one,
    /// to run up to `searches` searches at once.
    pub async fn load(path: &Path, name: Option<&str>, searches: usize) -> anyhow::Result<Self> {
        let bundle = match name {
            Some(name) => Bundle::from_bundle_named(path, name).await?,
            None => Bundle::from_bundle(path).await?,
        };
        Self::new(bundle, searches)
    }

    pub fn new(bundle: Bundle, searches: usize) -> anyhow::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(searches)
            .max_blocking_threads(searches)
            .thread_name("pipeline")
            .enable_all()
            .build()?;
        Ok(Pipeline {
            bundle,
            runtime: Some(runtime),
        })
    }

    /// Runs the pipeline over `text`, giving the JSON it answers with.
    /// `config` holds each command's configuration under the command's id.
    ///
    /// Dropping the future cancels the run: it ends once the tokenizer has done
    /// the line it is on, the grammar the sentences it has read, or a search
    /// its word.
    pub async fn run(
        self: &Arc<Self>,
        config: serde_json::Value,
        text: String,
    ) -> Result<serde_json::Value, StatusCode> {
        let runtime = self.runtime.as_ref().expect("only dropping takes it");
        let pipeline = Arc::clone(self);
        // Dropping the set, unlike a JoinHandle, ends its task.
        let mut task = JoinSet::new();
        task.spawn_on(
            async move { run(&pipeline.bundle, config, text).await },
            runtime.handle(),
        );
        match task.join_next().await {
            Some(Ok(output)) => output,
            failed => {
                tracing::error!("The pipeline's task failed: {:?}", failed);
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    }
}

impl Drop for Pipeline {
    /// tokio panics when a runtime is dropped within another, unless it is
    /// shut down like this.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

async fn run(
    bundle: &Bundle,
    config: serde_json::Value,
    text: String,
) -> Result<serde_json::Value, StatusCode> {
    tracing::debug!("pipeline: config={config}");
    tracing::debug!("pipeline: creating");
    let pipeline = match bundle.create(config).await {
        Ok(pipeline) => pipeline,
        Err(e) => {
            tracing::error!("Failed to create pipeline: {:?}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    tracing::debug!("pipeline: created, forwarding input");
    let mut stream = pipeline.forward(PipelineValue::String(text)).await;

    tracing::debug!("pipeline: awaiting stream.next()");
    match stream.next().await {
        Some(Ok(PipelineValue::Json(output))) => {
            tracing::debug!("pipeline: got output");
            Ok(output)
        }
        Some(Ok(x)) => {
            tracing::error!("{:?}", x);
            tracing::error!("Unexpected output type from pipeline");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Some(Err(e)) => {
            tracing::error!("Failed to process text: {:?}", e);
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
        None => {
            tracing::error!("No output from pipeline");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
