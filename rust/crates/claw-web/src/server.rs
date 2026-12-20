//! The HTTP side: the page and its assets, the JSON API and the event
//! stream.
//!
//! Every chat can run commands on this machine, so every request must carry
//! the access token: the link claw prints (`/?token=…`) sets it as an
//! HttpOnly, SameSite=Strict cookie. On top of that the Host header must be
//! one the server listens as (no DNS rebinding), and requests that change
//! anything must send `X-Claw: 1` and, when the browser sends an Origin, come
//! from this origin (no cross-site requests). Pages get a strict Content
//! Security Policy, and local files are served sandboxed.

use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use claw_desktop::{expand_path, sessions, settings};
use futures_util::stream::{self, Stream};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};

use crate::render;
use crate::state::{drop_agents, Web};

const INDEX_HTML: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const APP_CSS: &str = include_str!("../assets/app.css");
const ICON_PNG: &[u8] = include_bytes!("../../claw-desktop/assets/icon.png");
const UPLOAD_LIMIT: usize = 64 * 1024 * 1024;
const FILE_LIMIT: u64 = 64 * 1024 * 1024;

const PAGE_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: http: https:; media-src 'self' blob:; connect-src 'self'; font-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
/// A served file is its own sandboxed origin: an SVG or HTML file in a
/// chat's folder can run nothing here.
const FILE_CSP: &str =
    "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; media-src 'self'";

#[derive(Clone)]
pub struct AppState {
    pub web: Arc<Mutex<Web>>,
    pub events: broadcast::Sender<String>,
    pub token: Arc<String>,
    pub cookie: Arc<String>,
    /// Host headers to accept; empty accepts any (listening on all
    /// addresses, where the name can't be known).
    pub hosts: Arc<Vec<String>>,
    pub hl_css: Arc<String>,
    pub quit: Arc<Notify>,
}

impl AppState {
    fn web(&self) -> MutexGuard<'_, Web> {
        self.web
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/state", get(get_state))
        .route("/events", get(events))
        .route("/chat/{id}", get(get_chat))
        .route("/chat/new", post(new_chat))
        .route("/chat/open", post(open_session))
        .route("/chat/{id}/send", post(send))
        .route("/chat/{id}/stop", post(stop))
        .route("/chat/{id}/retry", post(retry))
        .route("/chat/{id}/decide", post(decide))
        .route("/chat/{id}/answer", post(answer))
        .route("/chat/{id}/model", post(set_model))
        .route("/chat/{id}/cwd", post(set_cwd))
        .route("/chat/{id}/rename", post(rename_chat))
        .route("/chat/{id}/close", post(close_chat))
        .route("/chat/{id}/stop_background", post(stop_background))
        .route("/sessions/delete", post(delete_sessions))
        .route("/sessions/rename", post(rename_session))
        .route("/rescan", post(rescan))
        .route("/prefs", post(set_prefs))
        .route("/projects/save", post(save_project))
        .route("/projects/delete", post(delete_project))
        .route("/projects/{index}/instructions", get(project_instructions))
        .route("/settings", get(get_settings))
        .route("/skills/install", post(install_skill))
        .route("/skills/delete", post(delete_skill))
        .route("/mcp/add", post(add_mcp))
        .route("/mcp/remove", post(remove_mcp))
        .route("/tools/toggle", post(toggle_tool))
        .route("/tasks/add", post(add_task))
        .route("/tasks/delete", post(delete_task))
        .route("/tasks/toggle", post(toggle_task))
        .route("/tasks/run", post(run_task))
        .route("/dirs", get(list_dirs))
        .route("/file", get(serve_file))
        .route(
            "/upload",
            post(upload).layer(DefaultBodyLimit::max(UPLOAD_LIMIT)),
        )
        .route("/open", post(open_path))
        .route("/quit", post(quit));
    Router::new()
        .route("/", get(index))
        .route(
            "/app.js",
            get(|| async { asset("text/javascript; charset=utf-8", APP_JS) }),
        )
        .route(
            "/app.css",
            get(|| async { asset("text/css; charset=utf-8", APP_CSS) }),
        )
        .route("/hl.css", get(hl_css))
        .route(
            "/icon.png",
            get(|| async { ([(header::CONTENT_TYPE, "image/png")], ICON_PNG) }),
        )
        .nest("/api", api)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

// ----- access ---------------------------------------------------------------

/// Compares without stopping at the first difference.
fn same_secret(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn cookie_token<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn query_token(query: Option<&str>) -> Option<&str> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == "token").then_some(value))
}

fn plain(status: StatusCode, text: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        text.to_string(),
    )
        .into_response()
}

const LOCKED_PAGE: &str = "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Claw</title><style>body{font:16px system-ui,sans-serif;background:#002b36;color:#93a1a1;display:grid;place-items:center;height:100vh;margin:0}main{max-width:34rem;padding:2rem}code{background:#073642;padding:.1rem .35rem;border-radius:4px;color:#2aa198}</style></head><body><main><h1>Claw</h1><p>This page needs the link that <code>claw --web</code> printed in its terminal (it ends in <code>?token=…</code>). Open that link once; this browser remembers it.</p></main></body></html>";

async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !state.hosts.is_empty() && !state.hosts.contains(&host) {
        return plain(StatusCode::MISDIRECTED_REQUEST, "Unknown host.");
    }
    let authorized =
        cookie_token(headers, &state.cookie).is_some_and(|token| same_secret(token, &state.token));
    if !authorized {
        // The printed link: remember the token and drop it from the address.
        if request.method() == Method::GET && request.uri().path() == "/" {
            if let Some(token) = query_token(request.uri().query()) {
                if same_secret(token, &state.token) {
                    let cookie = format!(
                        "{}={}; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000",
                        state.cookie, state.token
                    );
                    let mut response = Redirect::to("/").into_response();
                    if let Ok(value) = HeaderValue::from_str(&cookie) {
                        response.headers_mut().insert(header::SET_COOKIE, value);
                    }
                    return response;
                }
            }
            return (
                StatusCode::UNAUTHORIZED,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                LOCKED_PAGE,
            )
                .into_response();
        }
        return plain(
            StatusCode::UNAUTHORIZED,
            "Open the link claw --web printed.",
        );
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        if headers.get("x-claw").and_then(|value| value.to_str().ok()) != Some("1") {
            return plain(StatusCode::FORBIDDEN, "Missing X-Claw header.");
        }
        if let Some(origin) = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
        {
            let expected = format!("http://{host}");
            if !origin.eq_ignore_ascii_case(&expected) {
                return plain(StatusCode::FORBIDDEN, "Cross-origin request refused.");
            }
        }
    }
    let is_file = request.uri().path() == "/api/file";
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(if is_file { FILE_CSP } else { PAGE_CSP }),
    );
    if !headers.contains_key(header::CACHE_CONTROL) {
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

// ----- page -----------------------------------------------------------------

async fn index() -> Response {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

fn asset(kind: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn hl_css(State(state): State<AppState>) -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        state.hl_css.as_str().to_string(),
    )
        .into_response()
}

// ----- results --------------------------------------------------------------

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn fail(message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": message.into()})),
    )
}

fn done() -> ApiResult {
    Ok(Json(json!({"ok": true})))
}

fn checked(result: Result<(), String>) -> ApiResult {
    result.map_err(fail)?;
    done()
}

// ----- state and events -----------------------------------------------------

async fn get_state(State(state): State<AppState>) -> Json<Value> {
    Json(state.web().state_json())
}

async fn get_chat(State(state): State<AppState>, UrlPath(id): UrlPath<u64>) -> ApiResult {
    state
        .web()
        .chat_json(id)
        .map(Json)
        .ok_or_else(|| fail("No such chat."))
}

async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let receiver = state.events.subscribe();
    let hello = stream::once(async { Ok(Event::default().data(r#"{"t":"hello"}"#)) });
    let updates = stream::unfold(receiver, |mut receiver| async move {
        let data = match receiver.recv().await {
            Ok(data) => data,
            // Too slow to keep up: the page fetches everything again.
            Err(broadcast::error::RecvError::Lagged(_)) => r#"{"t":"resync"}"#.to_string(),
            Err(broadcast::error::RecvError::Closed) => return None,
        };
        Some((Ok(Event::default().data(data)), receiver))
    });
    Sse::new(futures_util::StreamExt::chain(hello, updates)).keep_alive(KeepAlive::default())
}

// ----- chats ----------------------------------------------------------------

#[derive(Deserialize)]
struct NewChat {
    cwd: Option<String>,
    #[serde(default)]
    incognito: bool,
}

async fn new_chat(State(state): State<AppState>, Json(body): Json<NewChat>) -> ApiResult {
    let cwd = body.cwd.map(|cwd| expand_path(cwd.trim()));
    let id = state.web().new_chat(cwd, body.incognito);
    Ok(Json(json!({"ok": true, "id": id})))
}

#[derive(Deserialize)]
struct PathBody {
    path: String,
}

async fn open_session(State(state): State<AppState>, Json(body): Json<PathBody>) -> ApiResult {
    let id = state
        .web()
        .open_session(Path::new(&body.path))
        .ok_or_else(|| fail("That chat is no longer on disk."))?;
    Ok(Json(json!({"ok": true, "id": id})))
}

#[derive(Deserialize)]
struct SendBody {
    text: String,
    edit: Option<usize>,
}

async fn send(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<SendBody>,
) -> ApiResult {
    checked(state.web().send(id, &body.text, body.edit))
}

async fn stop(State(state): State<AppState>, UrlPath(id): UrlPath<u64>) -> ApiResult {
    state.web().stop(id);
    done()
}

async fn retry(State(state): State<AppState>, UrlPath(id): UrlPath<u64>) -> ApiResult {
    checked(state.web().retry(id))
}

#[derive(Deserialize)]
struct Decide {
    request: u64,
    decision: String,
}

async fn decide(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<Decide>,
) -> ApiResult {
    checked(state.web().decide(id, body.request, &body.decision))
}

#[derive(Deserialize)]
struct Answer {
    request: u64,
    text: String,
}

async fn answer(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<Answer>,
) -> ApiResult {
    checked(state.web().answer(id, body.request, &body.text))
}

#[derive(Deserialize)]
struct Choice {
    choice: String,
}

async fn set_model(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<Choice>,
) -> ApiResult {
    checked(state.web().set_model(id, &body.choice))
}

async fn set_cwd(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<PathBody>,
) -> ApiResult {
    checked(state.web().set_cwd(id, &body.path))
}

#[derive(Deserialize)]
struct Title {
    title: String,
}

async fn rename_chat(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<Title>,
) -> ApiResult {
    checked(state.web().rename_chat(id, &body.title))
}

async fn close_chat(State(state): State<AppState>, UrlPath(id): UrlPath<u64>) -> ApiResult {
    let retired = state.web().close_chat(id);
    drop_agents(retired);
    done()
}

#[derive(Deserialize)]
struct Job {
    job: Option<String>,
}

async fn stop_background(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<u64>,
    Json(body): Json<Job>,
) -> ApiResult {
    state.web().stop_background(id, body.job.as_deref());
    done()
}

// ----- sessions -------------------------------------------------------------

#[derive(Deserialize)]
struct Paths {
    paths: Vec<PathBuf>,
}

async fn delete_sessions(State(state): State<AppState>, Json(body): Json<Paths>) -> ApiResult {
    let retired = state.web().delete_sessions(&body.paths);
    drop_agents(retired);
    done()
}

#[derive(Deserialize)]
struct RenameSession {
    path: PathBuf,
    title: String,
}

async fn rename_session(
    State(state): State<AppState>,
    Json(body): Json<RenameSession>,
) -> ApiResult {
    checked(state.web().rename_session(&body.path, &body.title))
}

async fn rescan(State(state): State<AppState>) -> ApiResult {
    {
        let mut web = state.web();
        if web.scanning {
            return done();
        }
        web.scanning = true;
        web.emit_state();
    }
    let web = state.web.clone();
    tokio::spawn(async move {
        let found =
            tokio::task::spawn_blocking(|| sessions::scan_workspaces(&sessions::home_dir(), 6))
                .await
                .unwrap_or_default();
        web.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add_scanned(found);
    });
    done()
}

async fn set_prefs(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult {
    checked(state.web().set_prefs(&body))
}

// ----- projects -------------------------------------------------------------

#[derive(Deserialize)]
struct ProjectBody {
    index: Option<usize>,
    name: String,
    path: String,
    #[serde(default)]
    instructions: String,
}

async fn save_project(State(state): State<AppState>, Json(body): Json<ProjectBody>) -> ApiResult {
    let chat = state
        .web()
        .save_project(body.index, &body.name, &body.path, &body.instructions)
        .map_err(fail)?;
    Ok(Json(json!({"ok": true, "id": chat})))
}

#[derive(Deserialize)]
struct Index {
    index: usize,
}

async fn delete_project(State(state): State<AppState>, Json(body): Json<Index>) -> ApiResult {
    checked(state.web().delete_project(body.index))
}

async fn project_instructions(
    State(state): State<AppState>,
    UrlPath(index): UrlPath<usize>,
) -> ApiResult {
    let path = state
        .web()
        .store
        .projects
        .get(index)
        .map(|project| project.path.clone())
        .ok_or_else(|| fail("No such project."))?;
    Ok(Json(json!({
        "ok": true,
        "instructions": claw_desktop::store::read_instructions(&path),
    })))
}

// ----- settings -------------------------------------------------------------

async fn get_settings(State(state): State<AppState>) -> Json<Value> {
    Json(state.web().settings_json())
}

#[derive(Deserialize)]
struct Source {
    source: String,
}

async fn install_skill(Json(body): Json<Source>) -> ApiResult {
    let source = body.source.trim().to_string();
    if source.is_empty() {
        return Err(fail("Give a folder, file or git URL."));
    }
    let names = tokio::task::spawn_blocking(move || settings::install_skill(&source))
        .await
        .map_err(|error| fail(error.to_string()))?
        .map_err(|error| fail(format!("Could not install: {error}")))?;
    Ok(Json(
        json!({"ok": true, "message": format!("Installed: {}", names.join(", "))}),
    ))
}

async fn delete_skill(Json(body): Json<PathBody>) -> ApiResult {
    let dir = PathBuf::from(&body.path);
    // Only an installed skill's folder, never any other.
    if !settings::list_skills().iter().any(|skill| skill.dir == dir) {
        return Err(fail("That is not an installed skill."));
    }
    settings::delete_skill(&dir).map_err(|error| fail(format!("Could not remove it: {error}")))?;
    Ok(Json(
        json!({"ok": true, "message": format!("Removed {}", sessions::short_path(&dir))}),
    ))
}

#[derive(Deserialize)]
struct McpBody {
    name: String,
    target: String,
    #[serde(default)]
    env: String,
}

async fn add_mcp(Json(body): Json<McpBody>) -> ApiResult {
    let name = body.name.trim().to_string();
    settings::add_mcp(&name, &body.target, &body.env).map_err(fail)?;
    Ok(Json(json!({
        "ok": true,
        "message": format!("Added {name}. New chats connect to it; open chats keep their tools."),
    })))
}

#[derive(Deserialize)]
struct Name {
    name: String,
}

async fn remove_mcp(Json(body): Json<Name>) -> ApiResult {
    settings::remove_mcp(&body.name).map_err(fail)?;
    Ok(Json(
        json!({"ok": true, "message": format!("Removed {}.", body.name)}),
    ))
}

#[derive(Deserialize)]
struct Toggle {
    tool: String,
    enabled: bool,
}

async fn toggle_tool(Json(body): Json<Toggle>) -> ApiResult {
    checked(settings::set_tool_enabled(&body.tool, body.enabled))
}

#[derive(Deserialize)]
struct TaskBody {
    name: String,
    schedule: String,
    #[serde(default)]
    folder: String,
    prompt: String,
}

async fn add_task(State(state): State<AppState>, Json(body): Json<TaskBody>) -> ApiResult {
    let message = state
        .web()
        .add_task(&body.name, &body.schedule, &body.folder, &body.prompt)
        .map_err(fail)?;
    Ok(Json(json!({"ok": true, "message": message})))
}

async fn delete_task(State(state): State<AppState>, Json(body): Json<Index>) -> ApiResult {
    checked(state.web().delete_task(body.index))
}

#[derive(Deserialize)]
struct TaskToggle {
    index: usize,
    enabled: bool,
}

async fn toggle_task(State(state): State<AppState>, Json(body): Json<TaskToggle>) -> ApiResult {
    checked(state.web().toggle_task(body.index, body.enabled))
}

async fn run_task(State(state): State<AppState>, Json(body): Json<Index>) -> ApiResult {
    let id = state.web().run_task(body.index).map_err(fail)?;
    Ok(Json(json!({"ok": true, "id": id})))
}

// ----- files ----------------------------------------------------------------

#[derive(Deserialize)]
struct DirQuery {
    path: Option<String>,
    #[serde(default)]
    hidden: bool,
}

/// The folders (and files) in a folder, for the page's folder picker.
async fn list_dirs(Query(query): Query<DirQuery>) -> ApiResult {
    let path = query
        .path
        .filter(|path| !path.trim().is_empty())
        .map_or_else(sessions::home_dir, |path| expand_path(path.trim()));
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let entries =
        std::fs::read_dir(&path).map_err(|error| fail(format!("{}: {error}", path.display())))?;
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && !query.hidden {
            continue;
        }
        let is_dir = entry.path().is_dir();
        if is_dir {
            dirs.push(name);
        } else {
            files.push(name);
        }
    }
    dirs.sort_by_key(|name| name.to_lowercase());
    files.sort_by_key(|name| name.to_lowercase());
    files.truncate(500);
    Ok(Json(json!({
        "ok": true,
        "path": path,
        "short": sessions::short_path(&path),
        "parent": path.parent(),
        "home": sessions::home_dir(),
        "dirs": dirs,
        "files": files,
    })))
}

fn content_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        // Everything else as text: never HTML or script on this origin.
        _ => "text/plain; charset=utf-8",
    }
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
    #[serde(default)]
    download: bool,
}

/// A local file a reply shows or links to.
async fn serve_file(Query(query): Query<FileQuery>) -> Response {
    let path = expand_path(query.path.trim());
    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return plain(StatusCode::NOT_FOUND, "Not a file."),
        Err(error) => return plain(StatusCode::NOT_FOUND, &error.to_string()),
    };
    if metadata.len() > FILE_LIMIT {
        return plain(StatusCode::PAYLOAD_TOO_LARGE, "Larger than 64 MB.");
    }
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) => return plain(StatusCode::NOT_FOUND, &error.to_string()),
    };
    let mut response = Response::new(Body::from(bytes));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(&path)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    if query.download {
        let name: String = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string())
            .chars()
            .map(|c| {
                if c.is_ascii_graphic() && c != '"' && c != '\\' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            headers.insert(header::CONTENT_DISPOSITION, value);
        }
    }
    response
}

#[derive(Deserialize)]
struct UploadQuery {
    name: String,
}

/// A file from the page (Attach, paste, drop), kept under
/// `~/.claw/web-uploads`; its path goes into the message.
async fn upload(Query(query): Query<UploadQuery>, body: Bytes) -> ApiResult {
    let name: String = Path::new(&query.name)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if name.trim_matches('.').is_empty() {
        "upload".to_string()
    } else {
        name
    };
    let dir = sessions::config_home().join("web-uploads");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| fail(error.to_string()))?;
    let path = dir.join(format!("{}-{name}", sessions::now_ms()));
    tokio::fs::write(&path, &body)
        .await
        .map_err(|error| fail(error.to_string()))?;
    Ok(Json(
        json!({"ok": true, "path": path, "url": render::file_url(&path)}),
    ))
}

/// Opens a folder or file on this machine (`xdg-open`).
async fn open_path(Json(body): Json<PathBody>) -> ApiResult {
    let path = expand_path(body.path.trim());
    if !path.exists() {
        return Err(fail(format!("{} does not exist.", path.display())));
    }
    std::process::Command::new("xdg-open")
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| fail(format!("xdg-open: {error}")))?;
    done()
}

async fn quit(State(state): State<AppState>) -> ApiResult {
    state.quit.notify_one();
    done()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_compare_exactly() {
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("abc", "abcd"));
    }

    #[test]
    fn cookie_and_query_tokens_are_found() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("a=1; claw_web_8787=xyz"),
        );
        assert_eq!(cookie_token(&headers, "claw_web_8787"), Some("xyz"));
        assert_eq!(cookie_token(&headers, "claw_web_1"), None);
        assert_eq!(query_token(Some("x=1&token=abc")), Some("abc"));
        assert_eq!(query_token(None), None);
    }

    #[test]
    fn only_media_is_served_as_itself() {
        assert_eq!(content_type(Path::new("a.PNG")), "image/png");
        assert_eq!(
            content_type(Path::new("a.html")),
            "text/plain; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("a.js")), "text/plain; charset=utf-8");
    }
}
