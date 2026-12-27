//! The requests, their tokens and their limits.
use crate::store::{Board, Store, Taken};
use axum::Json;
use axum::Router;
use crate::flood::{Flood, Verdict, out_message};
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use infinity::server::{Config, Server};
use ob_infinity::records::{Batch, MAX_EVENT_BYTES, MAX_EVENTS, MODES};
use serde_json::json;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Requests a player may make at once, and how long one takes to come back.
const BURST: f64 = 20.0;
const REFILL: Duration = Duration::from_secs(3);

/// The Infinity network this server belongs to.
#[derive(Clone, Default)]
pub struct Network {
    /// The Identity Provider whose players it knows.
    pub identity: String,
    /// The server's own key, made on the first start. The network's public keys are kept beside it (`.network`), so a
    /// start while the network is away lets players in too.
    pub key_file: PathBuf,
    /// The app's secret, which makes the server the app's own. Empty: none. It must never be in a log.
    pub secret: String,
}

/// What else a server may be told of itself.
pub struct Options {
    /// Its other public addresses, under which players reach the same server: their passes are taken too.
    pub also: Vec<String>,
    /// The flood rule, shared with the meeting server.
    pub flood: Arc<Flood>,
    /// The meeting server's UDP port, when it runs beside this one.
    pub meeting: Option<u16>,
}

impl Default for Options {
    /// With the flood rule watching ([`crate::flood::Mode::Watch`]).
    fn default() -> Options {
        Options { also: Vec::new(), flood: Flood::new(Default::default()), meeting: None }
    }
}

pub struct App {
    store: Mutex<Store>,
    /// Check the passes, one for each address, and keep the network's keys fresh on threads of their own. They only say
    /// who a player is: all that is kept of one, and counted against them, is by their name and the same for all.
    network: Vec<Server>,
    meeting: Option<u16>,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
    flood: Arc<Flood>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct No(StatusCode, &'static str);

impl IntoResponse for No {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": {"code": self.1}}))).into_response()
    }
}

impl From<rusqlite::Error> for No {
    fn from(e: rusqlite::Error) -> No {
        log::error!("store: {e}");
        No(StatusCode::INTERNAL_SERVER_ERROR, "STORE")
    }
}

impl App {
    /// `url`: this server's public address, which the passes are made out to. `Err`: why the server cannot run, in plain
    /// words.
    pub fn new(store: Store, url: &str, network: Network) -> Result<Arc<App>, String> {
        App::with(store, url, network, Options::default())
    }

    pub fn with(store: Store, url: &str, network: Network, options: Options) -> Result<Arc<App>, String> {
        let bare = |url: &str| url.trim().trim_end_matches('/').to_string();
        let mut addresses = vec![bare(url)];
        for also in options.also.iter().map(|a| bare(a)) {
            if !addresses.contains(&also) {
                addresses.push(also);
            }
        }
        let open = |address: &str, secret: &str, key_file: PathBuf, about: String| {
            Server::open(Config {
                secret_key: secret.into(),
                game: ob_infinity::GAME.into(),
                version: env!("CARGO_PKG_VERSION").into(),
                address: address.into(),
                key_file,
                identity: network.identity.clone(),
                log: infinity::Log::new(move |line| log::info!("infinity{about}: {line}")),
                // Lobbies are their hosts' own to list, and the boards are here: nothing to tell the network.
                ..Config::default()
            })
        };
        let beside = |more: &str| {
            let mut name = network.key_file.clone().into_os_string();
            name.push(more);
            PathBuf::from(name)
        };
        // Read before the first one runs, which writes them again.
        let keys = std::fs::read(beside(".network"));
        // First, and alone with its key file: while another server runs with it, nothing of that one is touched.
        let mut servers = vec![open(&addresses[0], &network.secret, network.key_file.clone(), String::new())?];
        for (n, address) in addresses.iter().enumerate().skip(1) {
            // The SDK's server knows one address and keeps its key file to itself, so each has its own. That key is of no
            // use to anybody, so it is made anew each time: a damaged one must not keep the server from starting.
            let key_file = beside(&format!(".also{n}"));
            let _ = std::fs::remove_file(&key_file);
            if let Ok(keys) = &keys {
                let _ = std::fs::write(beside(&format!(".also{n}.network")), keys);
            }
            match open(address, "", key_file, format!(" ({address})")) {
                Ok(s) => servers.push(s),
                // Mistyped: said at once, as for the first.
                Err(why) if why.contains("is not a server's address") => return Err(why),
                Err(why) => log::error!("players' passes for {address} are NOT taken, the others are: {why}"),
            }
        }
        let Options { flood, meeting, .. } = options;
        Ok(Arc::new(App { store: Mutex::new(store), network: servers, meeting, buckets: Mutex::default(), flood }))
    }

    fn allowed(&self, who: &str) -> bool {
        let mut b = lock(&self.buckets);
        let now = Instant::now();
        let grown = |(left, at): (f64, Instant)| (left + (now - at).as_secs_f64() / REFILL.as_secs_f64()).min(BURST);
        if b.len() > 10_000 {
            b.retain(|_, v| grown(*v) < BURST);
        }
        let left = b.get(who).map_or(BURST, |v| grown(*v));
        b.insert(who.into(), (left - if left >= 1.0 { 1.0 } else { 0.0 }, now));
        left >= 1.0
    }

    fn who(&self, h: &HeaderMap) -> Result<String, No> {
        let token = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        let token = token.ok_or(No(StatusCode::UNAUTHORIZED, "TOKEN_REQUIRED"))?;
        let mut waits = false;
        for address in &self.network {
            match address.check(token) {
                Ok(p) => return Ok(p.name),
                Err(code) => waits |= code == infinity::code::WAIT,
            }
        }
        let why = if waits { "the network's keys are not here yet" } else { "it is no good here" };
        log::info!("token refused: {why}");
        Err(No(StatusCode::UNAUTHORIZED, "TOKEN_INVALID"))
    }

    pub fn router(self: Arc<App>) -> Router {
        Router::new()
            .route("/v1/events", post(events).layer(DefaultBodyLimit::max(MAX_EVENTS * MAX_EVENT_BYTES + 1024)))
            .route("/v1/players/{name}", get(player))
            .route("/v1/boards/month", get(month))
            .route("/v1/boards/{mode}/{track}", get(board))
            .route("/v1/health", get(health))
            .layer(axum::middleware::from_fn_with_state(self.clone(), counted))
            .with_state(self)
    }
}

/// Serves `app` on `l` until `stop`. Blocks.
pub fn serve(
    app: Arc<App>,
    l: std::net::TcpListener,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    rt.block_on(async {
        l.set_nonblocking(true)?;
        let service = app.router().into_make_service_with_connect_info::<SocketAddr>();
        axum::serve(tokio::net::TcpListener::from_std(l)?, service).with_graceful_shutdown(stop).await
    })
}

/// The player's address: the connection's, or behind the operator's proxy on this machine, the last address its
/// `X-Forwarded-For` names (the one the proxy itself saw). `None`: a local request that names none.
fn address(peer: Option<SocketAddr>, h: &HeaderMap) -> Option<IpAddr> {
    let peer = peer?.ip().to_canonical();
    if !peer.is_loopback() {
        return Some(peer);
    }
    let forwarded = h.get_all("x-forwarded-for").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(",");
    let last = forwarded.rsplit(',').map(str::trim).find(|s| !s.is_empty());
    let real = || h.get("x-real-ip").and_then(|v| v.to_str().ok()).map(str::trim);
    last.or_else(real).and_then(|s| s.parse::<IpAddr>().ok()).map(|a| a.to_canonical())
}

/// The flood rule (`crate::flood`), for every request: counted against the player signed in, else the address.
async fn counted(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let addr = address(peer, req.headers());
    let path = req.uri().path();
    let kind = match path {
        "/v1/events" => "events",
        "/v1/health" => "health",
        "/v1/boards/month" => "month",
        _ if path.starts_with("/v1/boards/") => "board",
        _ if path.starts_with("/v1/players/") => "player",
        _ => "other",
    };
    let name = app.who(req.headers()).ok();
    match app.flood.request(name.as_deref(), addr, kind) {
        Verdict::Pass => next.run(req).await,
        Verdict::Refuse => ([(header::RETRY_AFTER, "1")], No(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED")).into_response(),
        Verdict::Out { secs } => {
            let body = json!({"error": {"code": "FLOODING", "message": out_message(secs), "retry_after": secs}});
            (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, secs.to_string())], Json(body)).into_response()
        }
    }
}

/// The store's work, off the threads that serve connections.
async fn with_store<T: Send + 'static>(
    app: Arc<App>,
    f: impl FnOnce(&mut Store) -> crate::store::Result<T> + Send + 'static,
) -> Result<T, No> {
    let done = tokio::task::spawn_blocking(move || f(&mut lock(&app.store))).await;
    Ok(done.map_err(|_| No(StatusCode::INTERNAL_SERVER_ERROR, "STORE"))??)
}

async fn events(State(app): State<Arc<App>>, head: HeaderMap, body: axum::body::Bytes) -> Result<Response, No> {
    let who = app.who(&head)?;
    if !app.allowed(&who.to_lowercase()) {
        let wait = [(header::RETRY_AFTER, "10")];
        return Ok((wait, No(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED")).into_response());
    }
    let batch: Batch = serde_json::from_slice(&body).map_err(|_| No(StatusCode::BAD_REQUEST, "BODY"))?;
    if batch.events.len() > MAX_EVENTS || batch.events.iter().any(|e| e.to_string().len() > MAX_EVENT_BYTES) {
        return Err(No(StatusCode::PAYLOAD_TOO_LARGE, "TOO_MUCH"));
    }
    let version = ob_infinity::clean(&batch.version, 32);
    let name = who.clone();
    let done = with_store(app, move |s| s.take(&name, &version, &batch.events, ob_infinity::unix_now())).await?;
    let refused: Vec<_> = done
        .iter()
        .enumerate()
        .filter_map(|(i, t)| if let Taken::Refused(why) = t { Some(json!({"event": i, "why": why})) } else { None })
        .collect();
    if !refused.is_empty() {
        log::warn!("{who}: refused {}", json!(refused));
    }
    Ok(Json(json!({"taken": done.len() - refused.len(), "refused": refused})).into_response())
}

async fn player(State(app): State<Arc<App>>, Path(name): Path<String>) -> Result<Response, No> {
    let s = with_store(app, move |s| s.stats(&name, ob_infinity::unix_now())).await?;
    s.map(|s| Json(s).into_response()).ok_or(No(StatusCode::NOT_FOUND, "NO_PLAYER"))
}

/// `meeting`: the UDP port of the meeting server on this machine, when it runs.
async fn health(State(app): State<Arc<App>>) -> Json<serde_json::Value> {
    let mut says = json!({"ok": true, "version": env!("CARGO_PKG_VERSION")});
    if let Some(port) = app.meeting {
        says["meeting"] = port.into();
    }
    Json(says)
}

fn limit(q: &HashMap<String, String>) -> u32 {
    q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(25).clamp(1, 100)
}

/// `?last=1`: last month's.
async fn month(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Result<Response, No> {
    let (back, n) = (u32::from(q.get("last").is_some_and(|v| v == "1")), limit(&q));
    let lines = with_store(app, move |s| s.months(back, ob_infinity::unix_now(), n)).await?;
    Ok(Json(json!({"lines": lines})).into_response())
}

/// `?by=lap` (the default), `?by=race&laps=N`, `?by=score`; `&reverse=1`.
async fn board(
    State(app): State<Arc<App>>,
    Path((mode, track)): Path<(String, u32)>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, No> {
    let get = |k: &str| q.get(k).map(String::as_str);
    let laps = get("laps").map_or(Some(1), |v| v.parse().ok());
    let by = match (get("by").unwrap_or("lap"), laps) {
        ("lap", _) => Board::Lap,
        ("race", Some(n)) => Board::Race(n),
        ("score", _) => Board::Score,
        _ => return Err(No(StatusCode::BAD_REQUEST, "BOARD")),
    };
    if !MODES.contains(&mode.as_str()) {
        return Err(No(StatusCode::NOT_FOUND, "NO_MODE"));
    }
    let (reverse, n) = (get("reverse") == Some("1"), limit(&q));
    let lines = with_store(app, move |s| s.board(by, &mode, track, reverse, n)).await?;
    Ok(Json(json!({"lines": lines})).into_response())
}
