//! One pipeline of the proofing bundle, run on threads of its own.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use divvun_runtime::{bundle::Bundle, modules::PipelineValue, util::worker::WorkerGone};
use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use tokio::{runtime::Runtime, sync::RwLock, task::JoinSet};

/// Loads a pipeline's bundle: when the worker starts, and again when one of its
/// threads has ended.
pub type Load = Box<dyn Fn() -> BoxFuture<'static, anyhow::Result<Bundle>> + Send + Sync>;

/// What a pipeline is given to see that it works.
pub const CHECK: &str = "health check";

/// A pipeline of the bundle, and the threads it runs on.
///
/// A search for suggestions can take seconds, and hundreds of megabytes that
/// its thread needs until it ends. `spell.suggest` and `divvun.cgspell` search
/// on the blocking threads of the tokio runtime they run in, so a runtime with
/// a set number of those bounds how many searches run at once, even while one
/// whose client has left finishes its last word. What is over that waits its
/// turn. The threads are the pipeline's own, so nothing it does holds up
/// `/health` or the other API.
///
/// The tokenizer and CG-3 also have a thread each in the bundle, which every
/// run shares. A text that makes one panic ends it, and every later run would
/// fail. So the bundle is then loaded again, which takes a fraction of a
/// second, as the models are still in memory. A restart of the worker would
/// take the other API down too, and with a text that is sent again and again,
/// every replica for minutes at a time.
pub struct Pipeline {
    bundle: RwLock<Arc<Bundle>>,
    load: Load,
    /// Whether loading the bundle again did not give a pipeline that works.
    broken: AtomicBool,
    runtime: Option<Runtime>,
}

impl Pipeline {
    /// Loads the pipeline `name` of the bundle at `path`, or its default one,
    /// to run up to `searches` searches at once.
    pub async fn load(
        path: &Path,
        name: Option<&'static str>,
        searches: usize,
    ) -> anyhow::Result<Self> {
        let path = path.to_path_buf();
        let load = move || {
            let path = path.clone();
            let load = async move {
                Ok(match name {
                    Some(name) => Bundle::from_bundle_named(path, name).await?,
                    None => Bundle::from_bundle(path).await?,
                })
            };
            load.boxed()
        };
        Self::new(Box::new(load), searches).await
    }

    pub async fn new(load: Load, searches: usize) -> anyhow::Result<Self> {
        let bundle = load().await?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(searches)
            .max_blocking_threads(searches)
            .thread_name("pipeline")
            .enable_all()
            .build()?;
        Ok(Pipeline {
            bundle: RwLock::new(Arc::new(bundle)),
            load,
            broken: AtomicBool::new(false),
            runtime: Some(runtime),
        })
    }

    /// The bundle, once it is loaded, if it is being loaded again.
    pub async fn bundle(&self) -> Arc<Bundle> {
        Arc::clone(&*self.bundle.read().await)
    }

    /// Whether every run fails, and only a restart of the worker may help.
    pub fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    /// Runs the pipeline over `text`, giving the JSON it answers with.
    /// `config` holds each command's configuration under the command's id. Fails
    /// with what went wrong.
    ///
    /// Dropping the future cancels the run: it ends once the tokenizer has done
    /// the line it is on, the grammar the sentences it has read, or a search
    /// its word.
    pub async fn run(
        self: &Arc<Self>,
        config: serde_json::Value,
        text: String,
    ) -> Result<serde_json::Value, String> {
        let runtime = self.runtime.as_ref().expect("only dropping takes it");
        let used = self.bundle().await;
        let bundle = Arc::clone(&used);
        // Dropping the set, unlike a JoinHandle, ends its task.
        let mut task = JoinSet::new();
        task.spawn_on(
            async move { run(&bundle, config, text).await },
            runtime.handle(),
        );
        let output = match task.join_next().await {
            Some(Ok(output)) => output,
            Some(Err(e)) => Err(format!("the run ended early: {e}")),
            None => Err("the run never began".to_string()),
        };
        if let Err(reason) = &output
            && reason.ends_with(&WorkerGone.to_string())
        {
            // A task of its own goes on if this request is dropped.
            let _ = tokio::spawn(Arc::clone(self).replace(used)).await;
        }
        output
    }

    /// Loads the bundle again, in place of `gone`, of which a thread has ended,
    /// and sees that it works. Runs that start meanwhile wait for it.
    async fn replace(self: Arc<Self>, gone: Arc<Bundle>) {
        let mut bundle = self.bundle.write().await;
        if !Arc::ptr_eq(&bundle, &gone) {
            return;
        }
        let loaded = self.load_again().await;
        self.broken.store(loaded.is_err(), Ordering::Relaxed);
        match loaded {
            Ok(loaded) => {
                *bundle = Arc::new(loaded);
                tracing::warn!("A thread of a pipeline ended, so the pipeline was loaded again");
            }
            Err(e) => tracing::error!(
                "A thread of a pipeline ended, and loading the pipeline again did not help: {e}"
            ),
        }
    }

    async fn load_again(&self) -> Result<Bundle, String> {
        let bundle = (self.load)().await.map_err(|e| format!("{e:#}"))?;
        run(&bundle, serde_json::json!({}), CHECK.to_string()).await?;
        Ok(bundle)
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
) -> Result<serde_json::Value, String> {
    tracing::debug!("pipeline: config={config}");
    tracing::debug!("pipeline: creating");
    let pipeline = bundle.create(config).await;
    let pipeline = pipeline.map_err(|e| format!("could not create the pipeline: {e}"))?;

    tracing::debug!("pipeline: created, forwarding input");
    let mut stream = pipeline.forward(PipelineValue::String(text)).await;

    tracing::debug!("pipeline: awaiting stream.next()");
    match stream.next().await {
        Some(Ok(PipelineValue::Json(output))) => {
            tracing::debug!("pipeline: got output");
            Ok(output)
        }
        Some(Ok(_)) => Err("the pipeline did not answer with JSON".to_string()),
        Some(Err(e)) => Err(format!("the pipeline failed: {e}")),
        None => Err("the pipeline gave no output".to_string()),
    }
}
