use anyhow::Context;
use clap::Parser;
use divvun_runtime::util::parse_accept_language;
use pipeline::Pipeline;
use poem::{
    EndpointExt, IntoResponse, Request, Route, get, handler,
    http::StatusCode,
    middleware::Cors,
    post,
    web::{Data, Html, Json, Query},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    future::Future,
    num::{NonZeroU64, NonZeroUsize},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::net::TcpListener;

mod logs;
mod pipeline;
mod serve;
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
    Data(grammar): Data<&Grammar>,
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

    let bundle = grammar.0.bundle().await;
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
    Data(grammar): Data<&Grammar>,
    Data(lang): Data<&Language>,
    Data(limit): Data<&TimeLimit>,
    Json(body): Json<ProcessInput>,
    Query(query): Query<ProcessQuery>,
    req: &Request,
) -> impl IntoResponse {
    let text = body.text.trim();
    let is_utf16 = match query.encoding.as_deref() {
        Some("utf-16") | None => true,
        Some("utf-8") => false,
        Some(enc) => {
            tracing::error!("Unsupported encoding: {}", logs::excerpt(enc));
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
        "process: {} bytes, encoding={}",
        text.len(),
        if is_utf16 { "utf-16" } else { "utf-8" }
    );

    let check = check_grammar(grammar, suggest_config, text);
    let (result_text, result_errs) = match checked("/grammar", text, *limit, check).await {
        Ok(report) => report,
        Err(answer) => return answer.into_response(),
    };

    tracing::debug!("process: {} errors", result_errs.len());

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

/// The text and the errors that the grammar pipeline gives for `text`, with
/// `config` for its `divvun.suggest`.
async fn check_grammar(
    grammar: &Grammar,
    config: serde_json::Value,
    text: &str,
) -> Result<(String, Vec<serde_json::Value>), String> {
    let bundle = grammar.0.bundle().await;
    let (id, _) = bundle
        .command::<divvun_runtime::modules::divvun::Suggest>(None)
        .ok_or("the bundle has no divvun.suggest command")?;
    let output = grammar
        .0
        .run(json!({ id: config }), text.to_string())
        .await?;
    let serde_json::Value::Object(mut report) = output else {
        return Err("the pipeline did not answer with a report".to_string());
    };
    let Some(serde_json::Value::Array(errors)) = report.remove("errors") else {
        return Err("the pipeline answered without an array of errors".to_string());
    };
    let checked = match report.remove("text") {
        Some(serde_json::Value::String(checked)) => checked,
        _ => text.to_string(),
    };
    // cg3.vislcg3 and cg3.mwesplit do not fail when the CG-3 engine does: they
    // log why, and give nothing to the commands after them.
    if checked.is_empty() && !text.is_empty() {
        return Err("the pipeline gave none of the text back, as when CG-3 fails".to_string());
    }
    Ok((checked, errors))
}

/// Waits for `check`, which `api` runs over `text`, for up to `limit`. If it
/// fails or takes longer, logs the text, since nothing else tells what went
/// wrong, and gives the status and the body to answer with.
async fn checked<T>(
    api: &str,
    text: &str,
    limit: TimeLimit,
    check: impl Future<Output = Result<T, String>>,
) -> Result<T, (StatusCode, String)> {
    let (reason, answer) = match tokio::time::timeout(limit.0, check).await {
        Ok(Ok(checked)) => return Ok(checked),
        Ok(Err(reason)) => (reason, (StatusCode::INTERNAL_SERVER_ERROR, String::new())),
        Err(_) => {
            let reason = format!("the text was not checked within {:?}", limit.0);
            let message = format!("{reason}: send it in shorter parts");
            (reason, (StatusCode::GATEWAY_TIMEOUT, message))
        }
    };
    let (text, reason) = (logs::excerpt(text), logs::excerpt(&reason));
    tracing::error!("{api} could not check {text}: {reason}");
    Err(answer)
}

const GRAMMAR_PAGE: &str = include_str!("../pages/grammar.html");
const SPELLER_PAGE: &str = include_str!("../pages/speller.html");

/// One of the test pages, for `lang`, with the style the two share.
fn page(html: &str, Language(lang): &Language) -> Html<String> {
    let lang = lang.as_deref().unwrap_or("unknown");
    let style = include_str!("../pages/style.css");
    Html(html.replace("%STYLE%", style).replace("%LANG%", lang))
}

/// The pipeline of the proofing bundle that `/speller` runs. `/grammar` runs
/// the bundle's default pipeline.
const SPELLER_PIPELINE: &str = "speller";

#[derive(Clone)]
struct Grammar(Arc<Pipeline>);

#[derive(Clone)]
struct Speller {
    pipeline: Arc<Pipeline>,
    search_budget: NonZeroU64,
}

#[derive(Debug, Clone)]
struct Language(Option<String>);

/// How long a request may take, waiting for its turn included.
#[derive(Clone, Copy)]
struct TimeLimit(Duration);

#[handler]
async fn process_get(Data(lang): Data<&Language>) -> impl IntoResponse {
    page(GRAMMAR_PAGE, lang)
}

#[handler]
async fn process_post(
    grammar: Data<&Grammar>,
    lang: Data<&Language>,
    limit: Data<&TimeLimit>,
    body: Json<ProcessInput>,
    query: Query<ProcessQuery>,
    req: &Request,
) -> impl IntoResponse {
    process(grammar, lang, limit, body, query, req).await
}

#[handler]
async fn speller_get(Data(lang): Data<&Language>) -> impl IntoResponse {
    page(SPELLER_PAGE, lang)
}

/// Checks each word of `text`, as `spell.suggest` splits it, with suggestions
/// for the correct words too.
async fn spell(speller: &Speller, text: &str) -> Result<Vec<speller::SpellerResult>, String> {
    let bundle = speller.pipeline.bundle().await;
    let config = speller::config(&bundle, speller.search_budget)?;
    let output = speller.pipeline.run(config, text.to_string()).await?;
    speller::results(output).map_err(|e| {
        format!("the {SPELLER_PIPELINE} pipeline did not answer as spell.suggest does: {e}")
    })
}

#[handler]
async fn speller_post(
    Data(speller): Data<&Speller>,
    Data(limit): Data<&TimeLimit>,
    Json(body): Json<speller::SpellerInput>,
) -> impl IntoResponse {
    let check = spell(speller, &body.text);
    match checked("/speller", &body.text, *limit, check).await {
        Ok(results) => Json(speller::SpellerResponse {
            text: body.text,
            results,
        })
        .into_response(),
        Err(answer) => answer.into_response(),
    }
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
///
/// It does fail once every run of a pipeline does, because a thread of its own
/// has ended and loading it again did not help. No text can bring that about,
/// only a bundle that no longer loads or works, so a restart is worth a try.
#[handler]
async fn health_check(req: &Request) -> impl IntoResponse {
    let works = |pipeline: Option<&Arc<Pipeline>>| pipeline.is_some_and(|p| !p.is_broken());
    if !works(req.data::<Grammar>().map(|g| &g.0))
        || !works(req.data::<Speller>().map(|s| &s.pipeline))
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
    let Some(grammar) = req.data::<Grammar>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let Some(lang) = req.data::<Language>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let Some(speller) = req.data::<Speller>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let Some(limit) = req.data::<TimeLimit>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let text = pipeline::CHECK;
    if let Err((status, _)) = checked("/speller", text, *limit, spell(speller, text)).await {
        return status.into_response();
    }

    let body = ProcessInput {
        text: text.to_string(),
        ignore: None,
        ignore_tags: None,
    };

    let query = ProcessQuery { encoding: None };

    let (grammar, lang, limit) = (Data(grammar), Data(lang), Data(limit));
    let res = process(grammar, lang, limit, Json(body), Query(query), req)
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

/// Reads the request's body, which may have at most `max` bytes.
async fn limit_body(mut request: Request, max: usize) -> poem::Result<Request> {
    let body = request.take_body().into_bytes_limit(max).await?;
    request.set_body(body);
    Ok(request)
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

    /// How many suggestion searches each of /grammar and /speller runs at once
    #[arg(long, env = "MAX_SEARCHES", default_value = "4")]
    max_searches: NonZeroUsize,

    /// Seconds a request may take before it is answered with 504
    #[arg(long, env = "REQUEST_TIME_LIMIT", default_value = "60")]
    request_time_limit: NonZeroU64,

    /// Bytes a request's body may have before it is answered with 413
    #[arg(long, env = "MAX_BODY_BYTES", default_value = "1048576")]
    max_body_bytes: usize,

    /// Nodes a word's suggestion search in /speller may pop before stopping
    #[arg(
        long,
        env = "SPELLER_SEARCH_BUDGET",
        default_value_t = speller::DEFAULT_SEARCH_BUDGET
    )]
    speller_search_budget: NonZeroU64,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    logs::init();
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

    let searches = cli.max_searches.get();
    let speller = Pipeline::load(&path, Some(SPELLER_PIPELINE), searches)
        .await
        .with_context(|| {
            format!("Failed to load the proofing bundle's {SPELLER_PIPELINE} pipeline")
        })?;
    speller::config(&*speller.bundle().await, cli.speller_search_budget)
        .map_err(anyhow::Error::msg)
        .with_context(|| {
            format!("The proofing bundle's {SPELLER_PIPELINE} pipeline cannot be configured")
        })?;
    let grammar = Pipeline::load(&path, None, searches)
        .await
        .context("Failed to load the proofing bundle's default pipeline")?;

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
        .data(Grammar(Arc::new(grammar)))
        .data(Speller {
            pipeline: Arc::new(speller),
            search_budget: cli.speller_search_budget,
        })
        .data(Language(cli.language))
        .data(TimeLimit(Duration::from_secs(cli.request_time_limit.get())))
        .before(move |request| limit_body(request, cli.max_body_bytes))
        .with(Cors::default());

    let listener = TcpListener::bind((cli.host.as_str(), cli.port))
        .await
        .with_context(|| format!("Failed to listen on {}:{}", cli.host, cli.port))?;
    let changed = async move {
        let _ = shutdown_rx.wait_for(|&v| v).await;
    };
    serve::serve(listener, app, changed, Duration::from_secs(30)).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use divvun_runtime::{
        bundle::Bundle,
        modules::{CommandDef, CommandRunner, Error, PipelineValue, PipelineValues, Ty},
        util::worker::Worker,
    };
    use futures_util::FutureExt;
    use poem::{Endpoint, test::TestClient};

    pub(crate) const LONG: TimeLimit = TimeLimit(Duration::from_secs(60));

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
            assert!(body.contains(".run-button"), "{path} has no style");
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

    /// An arc of a transducer: its input and output symbol, the state it goes
    /// to, and its weight.
    type Edge = (u16, u16, u32, f32);

    const ALPHABET: [&str; 5] = ["@_EPSILON_SYMBOL_@", "c", "a", "t", "k"];

    /// Writes a THFST transducer over `ALPHABET` into the directory `dir`: for
    /// each state, whether it is final, and its arcs, which must have arcs on
    /// one input symbol next to each other.
    fn write_thfst(dir: &Path, states: &[(bool, &[Edge])]) {
        const TRANSITION_TABLE: u32 = 0x8000_0000;
        let width = ALPHABET.len() as u32 + 1;
        let (mut index, mut transitions, mut arcs_before) = (Vec::new(), Vec::new(), 0);
        let mut entry = |symbol: u16, target: u32| {
            index.extend(symbol.to_le_bytes());
            index.extend(0u16.to_le_bytes());
            index.extend(target.to_le_bytes());
        };
        for (is_final, arcs) in states {
            entry(0xFFFF, if *is_final { 0 } else { u32::MAX });
            for symbol in 0..ALPHABET.len() as u16 {
                match arcs.iter().position(|arc| arc.0 == symbol) {
                    Some(at) => entry(symbol, TRANSITION_TABLE + arcs_before + at as u32),
                    None => entry(0xFFFF, u32::MAX),
                }
            }
            for (input, output, target, weight) in *arcs {
                transitions.extend(input.to_le_bytes());
                transitions.extend(output.to_le_bytes());
                transitions.extend((target * width).to_le_bytes());
                transitions.extend(weight.to_le_bytes());
            }
            arcs_before += arcs.len() as u32;
        }
        let alphabet = json!({
            "key_table": ALPHABET,
            "initial_symbol_count": ALPHABET.len(),
            "flag_state_size": 0,
            "length": ALPHABET.len(),
            "string_to_symbol": { "c": 1, "a": 2, "t": 3, "k": 4 },
            "operations": {},
            "identity_symbol": null,
            "unknown_symbol": null,
        });
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("alphabet"), alphabet.to_string()).unwrap();
        std::fs::write(dir.join("index"), index).unwrap();
        std::fs::write(dir.join("transition"), transitions).unwrap();
    }

    /// A speller whose `spell.suggest` command is named `command_id`, with
    /// `lexicon` and `errors` transducers, capped at `search_budget`.
    async fn speller_with(
        command_id: &str,
        lexicon: &[(bool, &[Edge])],
        errors: &[(bool, &[Edge])],
        search_budget: NonZeroU64,
    ) -> Speller {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        write_thfst(&assets.join("lexicon"), lexicon);
        write_thfst(&assets.join("errors"), errors);
        let pipeline = json!({
            "entry": { "value_type": "string" },
            "output": { "ref": command_id },
            "commands": {
                command_id: {
                    "module": "spell",
                    "command": "suggest",
                    "args": {
                        "lexicon_path": { "type": "path", "value": "lexicon" },
                        "mutator_path": { "type": "path", "value": "errors" },
                    },
                    "input": { "ref": "#/entry" },
                    "returns": "json",
                },
            },
        });
        let bundle =
            json!({ "version": 1, "default": "speller", "pipelines": { "speller": pipeline } });
        std::fs::write(dir.path().join("pipeline.json"), bundle.to_string()).unwrap();
        Speller {
            pipeline: load(dir, 1).await,
            search_budget,
        }
    }

    /// A speller that knows the one word `cat`, and may write a `k` as a `c` at
    /// a weight of 5.1, to which divvun-fst adds 10 for a change to the first
    /// letter.
    pub(crate) async fn speller_of_cat() -> Speller {
        let lexicon: [(bool, &[Edge]); 4] = [
            (false, &[(1, 1, 1, 0.0)]),
            (false, &[(2, 2, 2, 0.0)]),
            (false, &[(3, 3, 3, 0.0)]),
            (true, &[]),
        ];
        let errors: [Edge; 5] = [
            (1, 1, 0, 0.0),
            (2, 2, 0, 0.0),
            (3, 3, 0, 0.0),
            (4, 4, 0, 0.0),
            (4, 1, 0, 5.1),
        ];
        speller_with(
            "speller",
            &lexicon,
            &[(true, &errors)],
            speller::DEFAULT_SEARCH_BUDGET,
        )
        .await
    }

    /// The default pipeline of the bundle in `dir`, which it keeps.
    async fn load(dir: tempfile::TempDir, searches: usize) -> Arc<Pipeline> {
        let dir = Arc::new(dir);
        let load = move || {
            let dir = Arc::clone(&dir);
            async move { Ok(Bundle::from_path(dir.path()).await?) }.boxed()
        };
        Arc::new(Pipeline::new(Box::new(load), searches).await.unwrap())
    }

    /// Writes to `path` a transducer that accepts nothing, in HFST's optimized
    /// lookup format: no entry of its two tables is in use.
    fn write_hfstol(path: &Path) {
        let mut file = b"HFST\0\x1a\0\0version\x003.3\0type\0HFST_OLW\0".to_vec();
        for symbols in [1u16, 1] {
            file.extend(symbols.to_le_bytes());
        }
        let (index, transitions, states, arcs, weighted) = (2u32, 1u32, 1u32, 0u32, 1u32);
        for number in [index, transitions, states, arcs, weighted] {
            file.extend(number.to_le_bytes());
        }
        file.extend([0; 8 * 4]);
        file.extend(b"@_EPSILON_SYMBOL_@\0");
        file.extend([0xFF; 2 * 6]);
        file.extend([0xFF; 8]);
        file.extend(f32::INFINITY.to_le_bytes());
        std::fs::write(path, file).unwrap();
    }

    /// A grammar checker of texts that are CG-3 streams: a grammar, which CG-3
    /// fails to run on a reading with the tag `Fail`, then `cg3.mwesplit`, and
    /// then `last`, commands that end in one named `report`.
    fn write_grammar(last: serde_json::Value) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        std::fs::create_dir(&assets).unwrap();
        write_hfstol(&assets.join("generator.hfstol"));
        let rules = "DELIMITERS = \"<.>\" ;\nADDCOHORT (Tag) AFTER (Fail) ;\n";
        std::fs::write(assets.join("grammar.cg3"), rules).unwrap();
        let mut commands = json!({
            "rules": {
                "module": "cg3",
                "command": "vislcg3",
                "args": { "model_path": { "type": "path", "value": "grammar.cg3" } },
                "input": { "ref": "#/entry" },
                "returns": "string",
            },
            "split": {
                "module": "cg3",
                "command": "mwesplit",
                "args": {},
                "input": { "ref": "rules" },
                "returns": "string",
            },
        });
        (commands.as_object_mut().unwrap()).extend(last.as_object().unwrap().clone());
        let pipeline = json!({
            "entry": { "value_type": "string" },
            "output": { "ref": "report" },
            "commands": commands,
        });
        std::fs::write(dir.path().join("pipeline.json"), pipeline.to_string()).unwrap();
        dir
    }

    fn suggest(input: &str) -> serde_json::Value {
        json!({
            "module": "divvun",
            "command": "suggest",
            "args": { "model_path": { "type": "path", "value": "generator.hfstol" } },
            "input": { "ref": input },
            "returns": "json",
        })
    }

    pub(crate) async fn grammar() -> Grammar {
        Grammar(load(write_grammar(json!({ "report": suggest("split") })), 4).await)
    }

    /// One whose `divvun.suggest` fails on every text, since it is given JSON.
    pub(crate) async fn grammar_that_fails() -> Grammar {
        let json = json!({
            "module": "cg3",
            "command": "to_json",
            "args": {},
            "input": { "ref": "split" },
            "returns": "json",
        });
        let last = json!({ "json": json, "report": suggest("json") });
        Grammar(load(write_grammar(last), 4).await)
    }

    /// `test.fragile` gives a text back, from a thread that every run shares,
    /// like that of `hfst.tokenize` or `cg3.vislcg3`, and panics on one that
    /// has the tag `Panic`.
    struct Fragile(Worker<String, String>);

    #[async_trait]
    impl CommandRunner for Fragile {
        async fn forward(
            self: Arc<Self>,
            input: PipelineValue,
            _config: Arc<serde_json::Value>,
        ) -> Result<PipelineValues, Error> {
            let output = self.0.call(input.try_into_string()?).await;
            let output = output.map_err(|e| Error::msg(format!("test::fragile: {e}")))?;
            Ok(output.into())
        }

        fn name(&self) -> &'static str {
            "test::fragile"
        }
    }

    inventory::submit! {
        &CommandDef {
            name: "fragile",
            module: "test",
            args: &[],
            init: |_, _| Box::pin(async {
                let give_back = || |text: String| {
                    assert!(!text.contains(" Panic"), "a text that makes a thread panic");
                    text
                };
                let worker = Worker::spawn("test::fragile", give_back);
                Ok(Arc::new(Fragile(worker.map_err(Error::wrap)?)) as _)
            }),
            returns: Ty::String,
            kind: None,
            schema: None,
            config: None,
            shape: None,
            config_shape: None,
        }
    }

    fn write_fragile_grammar() -> tempfile::TempDir {
        let fragile = json!({
            "module": "test",
            "command": "fragile",
            "args": {},
            "input": { "ref": "split" },
            "returns": "string",
        });
        write_grammar(json!({ "fragile": fragile, "report": suggest("fragile") }))
    }

    pub(crate) async fn fragile_grammar() -> Grammar {
        Grammar(load(write_fragile_grammar(), 4).await)
    }

    /// The CG-3 stream of a text that says `word` `length` times, each with the
    /// tag `tag`.
    pub(crate) fn stream(word: &str, tag: &str, length: usize) -> String {
        format!("\"<{word}>\"\n\t\"{word}\" {tag}\n").repeat(length)
    }

    pub(crate) fn api(
        grammar: Grammar,
        speller: Speller,
        limit: TimeLimit,
    ) -> TestClient<impl Endpoint> {
        let app = routes().data(grammar).data(speller).data(limit);
        TestClient::new(app.data(Language(None)))
    }

    /// The status `api` answers `text` with, and its body.
    pub(crate) async fn post(
        client: &TestClient<impl Endpoint>,
        api: &str,
        text: &str,
    ) -> (StatusCode, String) {
        let request = client.post(api).body_json(&json!({ "text": text }));
        let response = request.send().await.0;
        let status = response.status();
        (status, response.into_body().into_string().await.unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_grammar_checker_gives_the_text_and_its_errors() {
        let client = api(grammar().await, speller_of_cat().await, LONG);
        let text = stream("ä", "N", 1) + ": \n" + &stream("čáhci", "N &typo", 1);
        let answer = concat!(
            r#"{"text":"ä čáhci","errs":[{"error_text":"čáhci","start_index":2,"end_index":7,"#,
            r#""error_code":"typo","description":"typo","suggestions":[],"title":"typo"}]}"#,
        );
        assert_eq!(
            post(&client, "/grammar", &text).await,
            (StatusCode::OK, answer.to_string())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_the_grammar_fails_on_is_an_error() {
        let speller = speller_of_cat().await;
        let client = api(grammar().await, speller.clone(), LONG);
        let failed = (StatusCode::INTERNAL_SERVER_ERROR, String::new());
        let fails = stream("guolli", "Fail", 1);
        assert_eq!(post(&client, "/grammar", &fails).await, failed);
        assert_eq!(post(&client, "/grammar", "").await.0, StatusCode::OK);

        let client = api(grammar_that_fails().await, speller, LONG);
        let text = stream("guolli", "N", 1);
        assert_eq!(post(&client, "/grammar", &text).await, failed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn each_request_gets_its_own_answer() {
        let client = Arc::new(api(grammar().await, speller_of_cat().await, LONG));
        let mut requests = Vec::new();
        for n in 0..1000 {
            let text = stream(&format!("word{n}"), "N &typo", 1 + n % 7);
            let alone = post(&client, "/grammar", &text).await;
            let word = format!(r#""error_text":"word{n}""#);
            assert_eq!(alone.1.matches(&word).count(), 1 + n % 7, "{}", alone.1);
            requests.push((text, alone));
        }
        let mut tasks = tokio::task::JoinSet::new();
        for n in 0..16 {
            let (client, requests) = (Arc::clone(&client), requests.clone());
            tasks.spawn(async move {
                let mut others = 0;
                for _ in 0..10 {
                    for (text, alone) in requests.iter().skip(n).step_by(16) {
                        others += usize::from(post(&client, "/grammar", text).await != *alone);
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
        let client = api(grammar().await, speller_of_cat().await, LONG);
        let short: Vec<String> = (0..5)
            .map(|n| stream(&format!("word{n}"), "N &typo", 1))
            .collect();
        let mut alone = Vec::new();
        for text in &short {
            alone.push(post(&client, "/grammar", text).await);
        }
        let long = stream("gone", "N &typo", 10_000);
        for wait in [5, 20, 80] {
            let request = post(&client, "/grammar", &long);
            let dropped = tokio::time::timeout(Duration::from_millis(wait), request);
            assert!(
                dropped.await.is_err(),
                "it was answered before it was dropped"
            );
            for (text, alone) in short.iter().zip(&alone) {
                assert_eq!(post(&client, "/grammar", text).await, *alone);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_speller_answers_each_word_as_divvun_worker_speller_did() {
        let app = (routes().data(speller_of_cat().await)).data(TimeLimit(Duration::from_secs(60)));
        let client = TestClient::new(app);
        for (text, results) in [
            (
                "kat, cat\r\n\\ 12\u{1F600}",
                concat!(
                    r#"{"word":"kat","is_correct":false,"suggestions":[{"value":"cat","weight":15.1}]},"#,
                    r#"{"word":"cat","is_correct":true,"suggestions":[{"value":"cat","weight":0.0}]},"#,
                    r#"{"word":"12","is_correct":true,"suggestions":[]}"#,
                ),
            ),
            (" .\n", ""),
            ("", ""),
        ] {
            let response = client
                .post("/speller")
                .body_json(&json!({ "text": text }))
                .send()
                .await;
            response.assert_status_is_ok();
            let text = serde_json::to_string(text).unwrap();
            response
                .assert_text(format!(r#"{{"text":{text},"results":[{results}]}}"#))
                .await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_over_the_time_limit_is_a_gateway_timeout() {
        let limit = TimeLimit(Duration::ZERO);
        let client = api(grammar().await, speller_of_cat().await, limit);
        let message = "the text was not checked within 0ns: send it in shorter parts";
        for (api, text) in [
            ("/speller", "kat ".repeat(1000)),
            ("/grammar", stream("kat", "N", 1000)),
        ] {
            let answer = post(&client, api, &text).await;
            assert_eq!(answer, (StatusCode::GATEWAY_TIMEOUT, message.to_string()));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_body_over_the_limit_is_too_large() {
        let app = (routes().data(speller_of_cat().await))
            .data(TimeLimit(Duration::from_secs(60)))
            .before(|request| limit_body(request, r#"{"text":"cat"}"#.len()));
        let client = TestClient::new(app);
        for (text, status) in [
            ("cat", StatusCode::OK),
            ("cats", StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let request = client.post("/speller").body_json(&json!({ "text": text }));
            request.send().await.assert_status(status);
        }
    }

    async fn health(client: &TestClient<impl Endpoint>) -> StatusCode {
        client.get("/health").send().await.0.status()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_that_makes_a_thread_panic_fails_alone() {
        let client = api(fragile_grammar().await, speller_of_cat().await, LONG);
        let (fine, panics) = (stream("guolli", "N", 1), stream("guolli", "Panic", 1));
        let alone = post(&client, "/grammar", &fine).await;
        assert_eq!(alone.0, StatusCode::OK);
        for _ in 0..20 {
            let answer = post(&client, "/grammar", &panics).await;
            assert_eq!(answer.0, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(health(&client).await, StatusCode::OK);
            assert_eq!(post(&client, "/grammar", &fine).await, alone);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn health_fails_once_a_pipeline_cannot_be_loaded_again() {
        let dir = write_fragile_grammar();
        let path = dir.path().to_path_buf();
        let load = move || {
            let path = path.clone();
            async move { Ok(Bundle::from_path(path).await?) }.boxed()
        };
        let grammar = Pipeline::new(Box::new(load), 4).await.unwrap();
        let client = api(Grammar(Arc::new(grammar)), speller_of_cat().await, LONG);
        drop(dir);
        assert_eq!(health(&client).await, StatusCode::OK);
        let answer = post(&client, "/grammar", &stream("guolli", "Panic", 1)).await;
        assert_eq!(answer.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(health(&client).await, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(post(&client, "/speller", "kat").await.0, StatusCode::OK);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_thread_that_ended_has_a_pipeline_loaded_again() {
        let speller = speller_of_cat().await;
        for (grammar, limit, text, status) in [
            (grammar().await, LONG, stream("guolli", "Fail", 1), 500),
            (
                grammar_that_fails().await,
                LONG,
                stream("guolli", "N", 1),
                500,
            ),
            (
                grammar().await,
                TimeLimit(Duration::ZERO),
                stream("guolli", "N", 1000),
                504,
            ),
        ] {
            let bundle = grammar.0.bundle().await;
            let client = api(grammar.clone(), speller.clone(), limit);
            assert_eq!(post(&client, "/grammar", &text).await.0, status);
            let long = stream("guolli", "N", 10_000);
            let dropped = post(&client, "/grammar", &long);
            let _ = tokio::time::timeout(Duration::from_millis(5), dropped).await;
            assert_eq!(health(&client).await, StatusCode::OK);
            assert!(Arc::ptr_eq(&bundle, &grammar.0.bundle().await));
        }
    }

    #[tokio::test]
    async fn health_fails_without_a_bundle() {
        client()
            .get("/health")
            .send()
            .await
            .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[test]
    fn speller_search_budget_defaults_and_rejects_zero() {
        let default = Cli::try_parse_from(["divvun-worker-proofing", "se.drb"]).unwrap();
        assert_eq!(
            default.speller_search_budget,
            speller::DEFAULT_SEARCH_BUDGET
        );
        assert_eq!(default.speller_search_budget.get(), 1_000_000);

        let custom = Cli::try_parse_from([
            "divvun-worker-proofing",
            "--speller-search-budget",
            "500000",
            "se.drb",
        ])
        .unwrap();
        assert_eq!(custom.speller_search_budget.get(), 500_000);

        let zero = Cli::try_parse_from([
            "divvun-worker-proofing",
            "--speller-search-budget",
            "0",
            "se.drb",
        ]);
        assert!(zero.is_err(), "zero search budget must be rejected");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn speller_config_targets_the_spell_suggest_command() {
        let lexicon: [(bool, &[Edge]); 4] = [
            (false, &[(1, 1, 1, 0.0)]),
            (false, &[(2, 2, 2, 0.0)]),
            (false, &[(3, 3, 3, 0.0)]),
            (true, &[]),
        ];
        let errors: [Edge; 5] = [
            (1, 1, 0, 0.0),
            (2, 2, 0, 0.0),
            (3, 3, 0, 0.0),
            (4, 4, 0, 0.0),
            (4, 1, 0, 5.1),
        ];
        let budget = NonZeroU64::new(123_456).unwrap();
        let custom = speller_with("custom_suggest", &lexicon, &[(true, &errors)], budget).await;
        let bundle = custom.pipeline.bundle().await;
        assert_eq!(
            speller::config(&bundle, budget),
            Ok(json!({ "custom_suggest": { "search_budget": 123_456 } }))
        );

        let grammar = grammar().await;
        let grammar_bundle = grammar.0.bundle().await;
        assert_eq!(
            speller::config(&grammar_bundle, budget),
            Err("the bundle has no spell.suggest command".to_string())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_speller_search_budget_caps_suggestions_for_any_command_id() {
        let lexicon: [(bool, &[Edge]); 4] = [
            (false, &[(1, 1, 1, 0.0)]),
            (false, &[(2, 2, 2, 0.0)]),
            (false, &[(3, 3, 3, 0.0)]),
            (true, &[]),
        ];
        let errors: [Edge; 5] = [
            (1, 1, 0, 0.0),
            (2, 2, 0, 0.0),
            (3, 3, 0, 0.0),
            (4, 4, 0, 0.0),
            (4, 1, 0, 5.1),
        ];

        // Budget of 1 stops on the first node popped, before reaching "cat".
        let tiny = speller_with(
            "custom_suggest",
            &lexicon,
            &[(true, &errors)],
            NonZeroU64::new(1).unwrap(),
        )
        .await;
        let client = TestClient::new(routes().data(tiny).data(LONG));
        assert_eq!(
            post(&client, "/speller", "kat").await,
            (
                StatusCode::OK,
                r#"{"text":"kat","results":[{"word":"kat","is_correct":false,"suggestions":[]}]}"#
                    .to_string()
            )
        );

        // The default budget finds "cat" on the same custom command id.
        let default = speller_with(
            "custom_suggest",
            &lexicon,
            &[(true, &errors)],
            speller::DEFAULT_SEARCH_BUDGET,
        )
        .await;
        let client = TestClient::new(routes().data(default).data(LONG));
        assert_eq!(
            post(&client, "/speller", "kat").await,
            (
                StatusCode::OK,
                r#"{"text":"kat","results":[{"word":"kat","is_correct":false,"suggestions":[{"value":"cat","weight":15.1}]}]}"#
                    .to_string()
            )
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_long_word_on_a_looping_lexicon_stops_at_the_search_budget() {
        // Lexicon accepting ("cat")+: 0 -c-> 1 -a-> 2 -t-> 3 (final), 3 -c-> 1.
        let lexicon: [(bool, &[Edge]); 4] = [
            (false, &[(1, 1, 1, 0.0)]),
            (false, &[(2, 2, 2, 0.0)]),
            (false, &[(3, 3, 3, 0.0)]),
            (true, &[(1, 1, 1, 0.0)]),
        ];
        // Error model with identity, deletions, insertions, and substitutions
        // (grouped by input symbol as write_thfst requires).
        let errors: [Edge; 15] = [
            (0, 1, 0, 2.0),
            (0, 2, 0, 2.0),
            (0, 3, 0, 2.0),
            (1, 0, 0, 2.0),
            (1, 1, 0, 0.0),
            (1, 2, 0, 2.0),
            (2, 0, 0, 2.0),
            (2, 2, 0, 0.0),
            (2, 3, 0, 2.0),
            (3, 0, 0, 2.0),
            (3, 1, 0, 2.0),
            (3, 3, 0, 0.0),
            (4, 0, 0, 2.0),
            (4, 1, 0, 2.0),
            (4, 4, 0, 0.0),
        ];

        let budget = NonZeroU64::new(500).unwrap();
        let speller = speller_with("speller", &lexicon, &[(true, &errors)], budget).await;
        let client = TestClient::new(routes().data(speller).data(LONG));

        // A long repeated word with an unfixable tail would otherwise fan out
        // across the looping lexicon until divvun-fst's 10M hard cap.
        let dos_word = format!("{}kkkkk", "cat".repeat(41));
        let started = std::time::Instant::now();
        let (status, body) = post(&client, "/speller", &dos_word).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "budgeted search took too long: {:?}",
            started.elapsed()
        );
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["results"][0]["word"], dos_word);
        assert_eq!(parsed["results"][0]["is_correct"], false);

        // Normal words on the same budgeted speller still work cleanly.
        let (status, body) = post(&client, "/speller", "cat").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["results"][0]["is_correct"], true);
        assert_eq!(parsed["results"][0]["suggestions"][0]["value"], "cat");
    }
}
