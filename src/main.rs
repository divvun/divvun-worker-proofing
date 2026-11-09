use anyhow::Context;
use clap::Parser;
use divvun_runtime::{bundle::Bundle, modules::PipelineValue, util::parse_accept_language};
use futures_util::StreamExt;
use poem::{
    EndpointExt, IntoResponse, Request, Route, Server, get, handler,
    http::StatusCode,
    listener::TcpListener,
    middleware::Cors,
    post,
    web::{Data, Html, Json, Query},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{path::Path, sync::Arc, time::Duration};

mod speller;

#[derive(serde::Deserialize)]
struct ProcessInput {
    text: String,
    ignore: Option<Vec<String>>,
    ignore_tags: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct GramcheckErrResponse {
    pub error_text: String,
    pub start_index: u32,
    pub end_index: u32,
    pub error_code: String,
    pub description: String,
    pub suggestions: Vec<String>,
    pub title: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct GramcheckResponse {
    pub text: String,
    pub errs: Vec<GramcheckErrResponse>,
}

#[derive(Deserialize)]
struct ProcessQuery {
    encoding: Option<String>,
}

#[handler]
async fn preferences_get(
    Data(bundle): Data<&Arc<Bundle>>,
    Data(lang): Data<&Language>,
    req: &Request,
) -> impl IntoResponse {
    // Extract and parse Accept-Language header for locale configuration
    let mut locales = if let Some(accept_lang) = req.header("Accept-Language") {
        parse_accept_language(accept_lang)
            .into_iter()
            .map(|(lang_id, _)| lang_id.to_string())
            .collect::<Vec<String>>()
    } else {
        Vec::new()
    };

    // Add default language as fallback if not already present
    if let Language(Some(lang)) = lang
        && !locales.contains(lang)
    {
        locales.push(lang.to_string());
    }

    let Some((_, suggest)) = bundle.command::<divvun_runtime::modules::divvun::Suggest>(None)
    else {
        tracing::error!("Suggest command not found in bundle");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let locales = locales.iter().map(|x| &**x).collect::<Vec<&str>>();
    let prefs = suggest.error_preferences(&locales);

    Json(json!({
        "error_tags": prefs,
    }))
    .into_response()
}

async fn process(
    Data(bundle): Data<&Arc<Bundle>>,
    Data(lang): Data<&Language>,
    Json(body): Json<ProcessInput>,
    Query(query): Query<ProcessQuery>,
    req: &Request,
) -> impl IntoResponse {
    let text = body.text.trim();
    let is_utf16 = match query.encoding.as_deref() {
        Some("utf-16") | None => true,
        Some("utf-8") => false,
        Some(enc) => {
            tracing::error!("Unsupported encoding: {}", enc);
            return StatusCode::BAD_REQUEST.into_response();
        }
    };

    // Extract and parse Accept-Language header for locale configuration
    let mut locales = if let Some(accept_lang) = req.header("Accept-Language") {
        parse_accept_language(accept_lang)
            .into_iter()
            .map(|(lang_id, _)| lang_id.to_string())
            .collect::<Vec<String>>()
    } else {
        Vec::new()
    };

    // Add default language as fallback if not already present
    if let Language(Some(lang)) = lang
        && !locales.contains(lang)
    {
        locales.push(lang.to_string());
    }

    // Build configuration with locales for suggestions
    let mut suggest_config = serde_json::json!({
        "locales": locales,
        "encoding": if is_utf16 { "utf-16" } else { "utf-8" },
    });

    // Handle ignore list - prefer 'ignore' over deprecated 'ignore_tags'
    let ignore_list = body.ignore.as_ref().or(body.ignore_tags.as_ref());
    if let Some(ignore_list) = ignore_list
        && !ignore_list.is_empty()
    {
        suggest_config["ignore"] = serde_json::json!(ignore_list);
    }

    tracing::info!(
        "process: text={:?}, encoding={}",
        text,
        if is_utf16 { "utf-16" } else { "utf-8" }
    );

    let (result_text, result_errs) = match run_pipeline(bundle, suggest_config, text).await {
        Ok(output) => output,
        Err(status) => return status.into_response(),
    };

    tracing::debug!("Pipeline output: {:?}", result_errs);

    let result = result_errs
        .iter()
        .filter_map(|obj| {
            let form = obj.get("form")?.as_str()?.to_string();
            let beg = obj.get("start")?.as_u64()? as u32;
            let end = obj.get("end")?.as_u64()? as u32;
            let err = obj.get("error_id")?.as_str()?.to_string();
            let title = obj
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let description = obj
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let suggestions = obj
                .get("suggestions")?
                .as_array()?
                .iter()
                .filter_map(|s| s.as_str().map(|s| s.to_string()))
                .collect();

            Some(GramcheckErrResponse {
                error_text: form,
                start_index: beg,
                end_index: end,
                error_code: err,
                title,
                description,
                suggestions,
            })
        })
        .collect::<Vec<_>>();

    Json(GramcheckResponse {
        text: result_text,
        errs: result,
    })
    .into_response()
}

/// Runs the bundle's pipeline over `text`, with `suggest_config` as its
/// suggest command's config, giving the text it checked and its errors.
async fn run_pipeline(
    bundle: &Bundle,
    suggest_config: serde_json::Value,
    text: &str,
) -> Result<(String, Vec<serde_json::Value>), StatusCode> {
    let Some((id, _)) = bundle.command::<divvun_runtime::modules::divvun::Suggest>(None) else {
        tracing::error!("Suggest command not found in bundle");
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    };

    let config = serde_json::json!({
        id: suggest_config
    });

    tracing::debug!("pipeline: config={config}");
    tracing::debug!("pipeline: creating");
    let mut pipeline = match bundle.create(config).await {
        Ok(pipeline) => pipeline,
        Err(e) => {
            tracing::error!("Failed to create pipeline: {:?}", e);
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    tracing::debug!("pipeline: created, forwarding input");
    let mut stream = pipeline
        .forward(PipelineValue::String(text.to_string()))
        .await;

    tracing::debug!("pipeline: awaiting stream.next()");
    let output = match stream.next().await {
        Some(output) => match output {
            Ok(output) => {
                tracing::debug!("pipeline: got output");
                output
            }
            Err(e) => {
                tracing::error!("Failed to process text: {:?}", e);
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        },
        None => {
            tracing::error!("No output from pipeline");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    match output {
        PipelineValue::Json(s) => match s {
            serde_json::Value::Object(obj) => {
                let text = obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or(text)
                    .to_string();
                let errs = match obj.get("errors") {
                    Some(serde_json::Value::Array(x)) => x.clone(),
                    _ => {
                        tracing::error!("Expected 'errors' array in pipeline output");
                        return Err(StatusCode::INTERNAL_SERVER_ERROR);
                    }
                };
                Ok((text, errs))
            }
            _ => {
                tracing::error!("Expected JSON object from pipeline");
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        },
        x => {
            tracing::error!("{:?}", x);
            tracing::error!("Unexpected output type from pipeline");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

const PAGE: &str = include_str!("../index.html");

/// The pipeline of the proofing bundle that `/speller` runs: its spelling
/// stages without its grammar checker's, so that a word is checked at the
/// cost of spelling it alone. `/grammar` runs the bundle's default pipeline.
const SPELLER_PIPELINE: &str = "speller";

/// The bundle loaded with its speller pipeline.
#[derive(Clone)]
struct Speller(Arc<Bundle>);

#[derive(Debug, Clone)]
struct Language(Option<String>);

#[handler]
async fn process_get(Data(lang): Data<&Language>) -> impl IntoResponse {
    Html(PAGE.replace("%LANG%", lang.0.as_deref().unwrap_or("unknown"))).into_response()
}

#[handler]
async fn process_post(
    bundle: Data<&Arc<Bundle>>,
    lang: Data<&Language>,
    body: Json<ProcessInput>,
    query: Query<ProcessQuery>,
    req: &Request,
) -> impl IntoResponse {
    process(bundle, lang, body, query, req).await
}

#[handler]
async fn speller_get(Data(lang): Data<&Language>) -> impl IntoResponse {
    Html(speller::PAGE.replace("%LANG%", lang.0.as_deref().unwrap_or("unknown"))).into_response()
}

#[handler]
async fn speller_post(
    Data(speller): Data<&Speller>,
    Json(body): Json<speller::SpellerInput>,
) -> impl IntoResponse {
    let misspellings = if speller::has_words(&body.text) {
        let input = speller::PipelineInput::new(&body.text);
        let config = serde_json::json!({ "encoding": "utf-8" });
        let errors = match run_pipeline(&speller.0, config, &input.text).await {
            Ok((_, errors)) => errors,
            Err(status) => return status.into_response(),
        };
        let errors = errors
            .into_iter()
            .filter_map(|e| serde_json::from_value::<speller::PipelineError>(e).ok())
            .collect();
        speller::misspellings(&input, errors)
    } else {
        Vec::new()
    };

    Json(speller::SpellerResponse {
        results: speller::check(&body.text, &misspellings),
        text: body.text,
    })
    .into_response()
}

/// Liveness/readiness endpoint. Deliberately does NOT run the grammar pipeline.
///
/// It used to call `process()` on the literal string "health check". Because
/// Kubernetes probes both point here, that made probes roughly 30x the real
/// request volume — 360 grammar passes an hour per replica against 9-14 actual
/// user requests. Every one of them occupied the worker.
///
/// The failure mode that caused was not subtle: a real document arriving while
/// probes were queued pushed the probe past its timeout, so liveness SIGKILLed a
/// perfectly healthy process (exit 137, nothing in the logs) and readiness pulled
/// every replica out of the load balancer at the same instant, returning 503s.
/// The health check was the outage.
///
/// Checking the shared state is what a probe actually needs here: the bundle is
/// loaded once at startup and `main` returns an error if that fails, so the
/// server never binds without a valid bundle. If these are present, the process
/// is up, its state is intact, and it is accepting connections.
///
/// This intentionally cannot detect a wedged pipeline. Running a full pass 6
/// times a minute to catch that is a bad trade — it caused far more downtime
/// than it ever detected. A pipeline that can wedge should be fixed there.
#[handler]
async fn health_check(req: &Request) -> impl IntoResponse {
    if req.data::<Arc<Bundle>>().is_none()
        || req.data::<Speller>().is_none()
        || req.data::<Language>().is_none()
    {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    StatusCode::OK.into_response()
}

/// Deep health check: runs one real pass through the grammar pipeline, and
/// one through the speller pipeline.
///
/// Intended for a Kubernetes `startupProbe`, which runs only until its first
/// success and then never runs again. That costs one pass per pod lifetime
/// instead of the ~360 an hour the old `/health` cost, while still refusing to
/// start a bundle that cannot process anything at all.
///
/// This exists because making `/health` cheap had a cost: grammar-fi-unstable
/// overflows its stack on any input, and once the cheap check stopped exercising
/// the pipeline the deployment reported 2/2 Ready while returning 502 to every
/// real request — and its ChronicallyBrokenDeployment alert resolved itself.
/// Silently-broken is worse than broken.
///
/// Do NOT point liveness or readiness at this. Pointing liveness here is what
/// caused workers to SIGKILL each other under load in the first place.
#[handler]
async fn health_check_deep(req: &Request) -> impl IntoResponse {
    let Some(bundle) = req.data::<Arc<Bundle>>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let Some(lang) = req.data::<Language>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let Some(speller) = req.data::<Speller>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let config = serde_json::json!({ "encoding": "utf-8" });
    if let Err(status) = run_pipeline(&speller.0, config, "health check").await {
        return status.into_response();
    }

    let body = ProcessInput {
        text: "health check".to_string(),
        ignore: None,
        ignore_tags: None,
    };

    let query = ProcessQuery { encoding: None };

    let res = process(Data(bundle), Data(lang), Json(body), Query(query), req)
        .await
        .into_response();

    res.status().into_response()
}

/// Both APIs, each under its own path so that one deployment serves both:
/// `/grammar` as divvun-worker-grammar served it at `/`, and `/speller` as
/// divvun-worker-speller did.
fn routes() -> Route {
    Route::new()
        .nest(
            "/grammar",
            Route::new()
                .at("/", post(process_post).get(process_get))
                .at("/preferences", get(preferences_get)),
        )
        .nest(
            "/speller",
            Route::new().at("/", post(speller_post).get(speller_get)),
        )
        .at("/health", get(health_check))
        .at("/health/deep", get(health_check_deep))
}

#[derive(Parser, Clone)]
#[command(author, version, about, long_about = None)]
struct Cli {
    /// Path to the proofing bundle (.drb)
    #[arg(required = true)]
    bundle_path: String,

    /// Default language for localizations
    #[arg(long, env = "DEFAULT_LANGUAGE")]
    language: Option<String>,

    /// Host to bind the server to
    #[arg(long, env = "HOST", default_value = "127.0.0.1")]
    host: String,

    /// Port to run the server on
    #[arg(long, env = "PORT", default_value_t = 4000)]
    port: u16,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();
    let cli = Cli::parse();

    loop {
        match run(cli.clone()).await {
            Ok(_) => {
                tracing::info!("Server stopped, restarting...");
            }
            Err(e) => {
                tracing::error!("Server error: {:?}", e);
                return Err(e);
            }
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let path = Path::new(&cli.bundle_path)
        .canonicalize()
        .context("Failed to canonicalize bundle path")?;

    tracing::info!("Loading proofing bundle from: {}", path.display());

    let initial_mtime = std::fs::metadata(&path)
        .context("Failed to read bundle file metadata")?
        .modified()
        .context("Failed to get modification time")?;

    let bundle = Arc::new(
        Bundle::from_bundle(&path)
            .await
            .context("Failed to load proofing bundle - ensure the .drb file is valid")?,
    );

    let pipelines = bundle.list_pipelines();
    if !pipelines.contains(&SPELLER_PIPELINE) {
        anyhow::bail!(
            "The proofing bundle has no {SPELLER_PIPELINE} pipeline for /speller, only {}",
            pipelines.join(", ")
        );
    }
    let speller = Speller(Arc::new(
        Bundle::from_bundle_named(&path, SPELLER_PIPELINE)
            .await
            .with_context(|| format!("Failed to load the {SPELLER_PIPELINE} pipeline"))?,
    ));

    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

    let watcher_path = path.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(5));
        loop {
            interval.tick().await;

            match std::fs::metadata(&watcher_path) {
                Ok(metadata) => match metadata.modified() {
                    Ok(mtime) if mtime != initial_mtime => {
                        tracing::info!("Bundle file changed, triggering restart");
                        let _ = shutdown_tx.send(true);
                        break;
                    }
                    Err(e) => {
                        tracing::error!("Failed to get modification time: {}", e);
                    }
                    _ => {}
                },
                Err(e) => {
                    tracing::error!("Failed to read bundle file metadata: {}", e);
                }
            }
        }
    });

    let app = routes()
        .data(bundle)
        .data(speller)
        .data(Language(cli.language))
        .with(Cors::default());

    Server::new(TcpListener::bind((cli.host, cli.port)))
        .run_with_graceful_shutdown(
            app,
            async move {
                let _ = shutdown_rx.wait_for(|&v| v).await;
            },
            Some(Duration::from_secs(30)),
        )
        .await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use poem::test::TestClient;

    fn client() -> TestClient<impl poem::Endpoint> {
        TestClient::new(routes().data(Language(Some("se".to_string()))))
    }

    #[tokio::test]
    async fn each_api_serves_its_page_with_or_without_a_trailing_slash() {
        let client = client();
        for (path, title) in [
            ("/grammar", "Divvun Grammar"),
            ("/grammar/", "Divvun Grammar"),
            ("/speller", "Divvun Speller"),
            ("/speller/", "Divvun Speller"),
        ] {
            let response = client.get(path).send().await;
            response.assert_status_is_ok();
            let body = response.0.into_body().into_string().await.unwrap();
            assert!(body.contains(title), "{path} is not the {title} page");
            assert!(
                body.contains("Language: se"),
                "{path} does not name the language"
            );
        }
    }

    #[tokio::test]
    async fn the_root_answers_neither_api() {
        let client = client();
        client
            .get("/")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
        client
            .post("/")
            .body_json(&serde_json::json!({"text": "vid"}))
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
        client
            .get("/preferences")
            .send()
            .await
            .assert_status(StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn health_fails_without_a_bundle() {
        client()
            .get("/health")
            .send()
            .await
            .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    }
}
