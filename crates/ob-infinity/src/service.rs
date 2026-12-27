//! The Infinity services on threads of their own. The game reads a [`Snapshot`] (when [`Service::revision`] moved) and
//! sends what it wants; it never waits on a socket. Two threads: one holds the friends' long poll, the other does
//! everything else.
use crate::beholder::{Beholder, Hosted, Lobby};
use crate::http::{Http, Method, QUICK, segment};
use crate::identity::{Session, Trouble, words};
use crate::records::{self, Event, Stats, What};
use crate::servers::{Missing, Servers};
use crate::token::{Keyring, code_of, code_shaped};
use crate::{GAME, clean, unix_now};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often a listing is renewed (Beholder hides one that is silent for 30 s).
const ANNOUNCE_EVERY: Duration = Duration::from_secs(20);
/// The least time between two announcements when something changed (12 a minute are taken).
const ANNOUNCE_GAP: Duration = Duration::from_secs(6);
const INVITES_EVERY: Duration = Duration::from_secs(5);
const ACTIVITY_GAP: Duration = Duration::from_secs(3);
const KEYS_EVERY: Duration = Duration::from_secs(1800);
/// An invitation is good this long.
pub const INVITE_LASTS: Duration = Duration::from_secs(300);
/// The Identity Provider holds a friends request this long when nothing changes.
const LONG_POLL: Duration = Duration::from_secs(40);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub identity: String,
    pub beholder: String,
    /// The game's version (lobbies of another one cannot be joined).
    pub version: String,
    /// The records server somebody named for this run. `None`: Beholder's list says where it is.
    pub records: Option<String>,
    /// Whether the player's races are recorded, and the file that keeps what the server has not taken yet.
    pub record: bool,
    pub records_file: Option<std::path::PathBuf>,
    /// The file that keeps where the servers were last, for when nobody says.
    pub servers_file: Option<std::path::PathBuf>,
}

/// How the player stands with Infinity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Connecting,
    Online,
    SignedOut,
    /// In words for the player.
    Problem(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Friend {
    pub name: String,
    pub online: bool,
    /// What they play (the operator's name for it, or its id).
    pub playing: Option<String>,
    /// The code of the lobby of this game they host and friends may join.
    pub lobby: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub from: String,
    pub code: String,
    /// When it stops being good.
    pub until: Instant,
}

/// Everything the menus show.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub status: Status,
    /// The gamertag.
    pub name: Option<String>,
    /// The account the Launcher has chosen, whether it can sign in or not. Another one than before takes `name` away
    /// until it is signed in.
    pub account: Option<String>,
    pub friends: Vec<Friend>,
    /// Who asks to be friends.
    pub requests: Vec<String>,
    pub invites: Vec<Invite>,
    /// The public lobbies as last asked for; `lobbies_at` counts the answers.
    pub lobbies: Vec<Lobby>,
    /// Why the last answer is none.
    pub lobbies_error: Option<String>,
    pub lobbies_at: u64,
    /// This game's own lobby on the list: `None` not announced, else whether it worked.
    pub listed: Option<Result<(), String>>,
    /// The player's races are recorded.
    pub records: bool,
    /// This player's record as last asked for.
    pub stats: Option<Result<Stats, String>>,
}

/// Who a lobby is made or joined as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// The gamertag, as the Identity Provider signs it.
    pub name: String,
    /// The Launcher's account it is of ([`Snapshot::account`]).
    pub account: String,
}

impl Who {
    /// The account the Launcher has chosen since, when it is another one.
    pub fn other<'a>(&self, now: &'a Snapshot) -> Option<&'a str> {
        now.account.as_deref().filter(|a| !a.eq_ignore_ascii_case(&self.account))
    }
}

/// What friends see this player do in this game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playing {
    /// The lobby's address ([`crate::token::server_of`] with the whole code, or [`crate::token::audience`]).
    pub server: String,
    pub joinable: bool,
}

enum Job {
    Lobbies,
    Invite { to: String, code: String },
    Accept(String),
    Stats,
}

/// What the game wants to be true.
#[derive(Clone, Default)]
struct Wanted {
    hosted: Option<Hosted>,
    playing: Option<Playing>,
}

struct Shared {
    session: Session,
    servers: Arc<Servers>,
    keys: Keyring,
    seen: Mutex<Snapshot>,
    /// Held from the reading of the Launcher's account to its note in `seen`, so that an older reading is never the last.
    looking: Mutex<()>,
    revision: AtomicU64,
    wanted: Mutex<Wanted>,
    notices: Mutex<Vec<String>>,
    stop: AtomicBool,
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut lock(&self.seen));
        self.revision.fetch_add(1, Ordering::Release);
    }
    fn notice(&self, t: impl Into<String>) {
        lock(&self.notices).push(t.into());
    }
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// Sleeps, but not past the end of the service.
    fn rest(&self, d: Duration) {
        let end = Instant::now() + d;
        while !self.stopping() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100).min(end.saturating_duration_since(Instant::now())));
        }
    }
    /// Notes which account the Launcher has chosen. What was known of another player goes. The account is what it was
    /// while the file has none or cannot be read: [`Shared::trouble`] says that.
    fn look(&self) -> Option<String> {
        let _one = lock(&self.looking);
        let was = lock(&self.seen).account.clone();
        let Some(now) = self.session.account() else { return was };
        if was.as_ref() != Some(&now) {
            self.update(|n| {
                if was.is_some_and(|w| !w.eq_ignore_ascii_case(&now)) {
                    n.name = None;
                    n.friends.clear();
                    n.requests.clear();
                    n.invites.clear();
                    n.stats = None;
                }
                n.account = Some(now.clone());
            });
        }
        Some(now)
    }
    fn trouble(&self, t: &Trouble) {
        let status = match t {
            Trouble::SignedOut => Status::SignedOut,
            t => Status::Problem(words(t)),
        };
        self.update(|s| {
            if status == Status::SignedOut {
                s.name = None;
            }
            s.status = status;
            s.friends.clear();
            s.requests.clear();
        });
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Service {
    shared: Arc<Shared>,
    jobs: Option<Sender<Job>>,
    /// To the records' thread, when races are recorded.
    records: Option<Sender<(String, Event)>>,
    /// Closed when the last messages (withdrawn, offline) are out.
    done: Receiver<()>,
}

/// What a lobby's start needs, on the thread that starts it: who this player is, and the keys to check others with.
#[derive(Clone)]
pub struct Papers(Arc<Shared>);

impl Papers {
    /// Who this device is signed in as.
    pub fn who(&self) -> Result<Who, String> {
        let signed = || self.0.session.signed().map(|s| s.name).map_err(|t| words(&t));
        let mut name = signed()?;
        loop {
            let account = self.0.look().unwrap_or_else(|| name.clone());
            // The same before and after: the account read between is this player's.
            let again = signed()?;
            if again == name {
                return Ok(Who { name, account });
            }
            name = again;
        }
    }
    /// The account the Launcher has chosen since `who` was read, when it is another one.
    pub fn other_than(&self, who: &Who) -> Option<String> {
        self.0.look();
        who.other(&lock(&self.0.seen)).map(Into::into)
    }
    /// A token for the lobby with this room part. Waits for the network.
    pub fn token(&self, room_part: &str) -> Result<String, String> {
        self.0.session.token_for_lobby(&crate::token::audience(room_part)).map_err(|t| words(&t))
    }
    /// The network's meeting server as `HOST:PORT`, or why there is none. Waits for the network.
    pub fn meeting(&self) -> Result<String, String> {
        self.0.servers.meeting()
    }
    /// The keys, fetched first when there are none. Waits for the network.
    pub fn keys(&self) -> Result<Keyring, String> {
        if self.0.keys.is_empty() {
            self.0.session.fetch_keys(&self.0.keys).map_err(|e| {
                log::warn!("infinity: keys: {e}");
                "Infinity cannot be reached right now.".to_string()
            })?;
        }
        Ok(self.0.keys.clone())
    }
    /// The keys as they are (they may come later): for a game that may have to take the lobby over.
    pub fn keyring(&self) -> Keyring {
        self.0.keys.clone()
    }
}

impl Service {
    pub fn start(cfg: &Config) -> Result<Service, String> {
        let http = Http::default();
        let session = Session::new(http.clone(), &cfg.identity)?;
        Self::start_with(cfg, http, session)
    }

    /// Tests (the game's too): as the player with this name and PIN, whoever is signed in on this device.
    #[doc(hidden)]
    pub fn start_as(cfg: &Config, name: &str, pin: &str) -> Result<Service, String> {
        let http = Http::default();
        let session = Session::of(http.clone(), &cfg.identity, name, pin)?;
        Self::start_with(cfg, http, session)
    }

    /// Tests: somebody else signs in while a service of [`Service::start_as`] runs.
    #[doc(hidden)]
    pub fn sign_in_as(&self, name: &str, pin: &str) -> Result<(), String> {
        self.shared.session.sign_in_as(name, pin)
    }

    fn start_with(cfg: &Config, http: Http, session: Session) -> Result<Service, String> {
        let beholder = Beholder::new(http.clone(), &cfg.beholder, &cfg.version)?;
        let servers =
            Arc::new(Servers::new(http.clone(), &cfg.beholder, cfg.records.as_deref(), cfg.servers_file.clone()));
        let shared = Arc::new(Shared {
            session,
            servers: servers.clone(),
            keys: Keyring::new(&cfg.identity),
            seen: Mutex::default(),
            looking: Mutex::default(),
            revision: AtomicU64::new(1),
            wanted: Mutex::default(),
            notices: Mutex::default(),
            stop: AtomicBool::new(false),
        });
        let mut records = None;
        if cfg.record {
            let (tx, rx) = channel();
            let mut out = records::Sender::new(http.clone(), servers, &cfg.version, cfg.records_file.clone());
            let s = shared.clone();
            let run = move || {
                while !s.stopping() {
                    match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok((who, e)) => out.add(who, e),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    if !s.stopping() {
                        out.step(&s.session);
                    }
                }
                // What came at the very end waits in the file for the next run.
                while let Ok((who, e)) = rx.try_recv() {
                    out.add(who, e);
                }
            };
            std::thread::Builder::new().name("infinity records".into()).spawn(run).map_err(|e| e.to_string())?;
            records = Some(tx);
            lock(&shared.seen).records = true;
        }
        let (jobs, rx) = channel();
        let (end, done) = channel();
        let spawn = |name: &str, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new().name(name.into()).spawn(f).map_err(|e| e.to_string())
        };
        let s = shared.clone();
        spawn("infinity friends", Box::new(move || friends_loop(&s)))?;
        let s = shared.clone();
        spawn(
            "infinity",
            Box::new(move || {
                Work { shared: &s, beholder, http, announced: None, activity: None, invites_at: None, keys_at: None }
                    .run(&rx);
                drop(end);
            }),
        )?;
        Ok(Service { shared, jobs: Some(jobs), records, done })
    }

    /// Moves when the snapshot changed.
    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }
    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared.seen).clone()
    }
    /// Lines for the player since the last call.
    pub fn take_notices(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.shared.notices))
    }
    pub fn papers(&self) -> Papers {
        Papers(self.shared.clone())
    }

    fn send(&self, j: Job) {
        if let Some(t) = &self.jobs {
            let _ = t.send(j);
        }
    }
    /// Asks for the public lobbies ([`Snapshot::lobbies_at`] moves with the answer).
    pub fn refresh_lobbies(&self) {
        self.send(Job::Lobbies);
    }
    /// Asks for this player's record ([`Snapshot::stats`]).
    pub fn refresh_stats(&self) {
        self.shared.update(|s| s.stats = None);
        self.send(Job::Stats);
    }
    /// Tells the records server what `who` did, now or when it can be reached and they are the one signed in.
    pub fn record(&self, who: &str, what: impl FnOnce(&str) -> What) {
        if let Some(t) = &self.records {
            let _ = t.send((who.into(), Event::new(what)));
        }
    }
    pub fn invite(&self, to: &str, code: &str) {
        self.send(Job::Invite { to: to.into(), code: code.into() });
    }
    pub fn accept_friend(&self, name: &str) {
        self.send(Job::Accept(name.into()));
    }
    /// Forgets an invitation (taken or turned down).
    pub fn drop_invite(&self, from: &str) {
        self.shared.update(|s| s.invites.retain(|i| i.from != from));
    }
    /// The public lobby this game hosts (`None`: none, or not a public one).
    pub fn set_hosted(&self, h: Option<Hosted>) {
        lock(&self.shared.wanted).hosted = h;
    }
    pub fn set_playing(&self, p: Option<Playing>) {
        lock(&self.shared.wanted).playing = p;
    }
}

impl Drop for Service {
    /// Withdraws the listing and goes offline, within a moment (both end by themselves otherwise).
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.jobs = None;
        self.records = None;
        let _ = self.done.recv_timeout(Duration::from_millis(2500));
    }
}

fn friends_loop(s: &Shared) {
    let mut cursor: Option<u64> = None;
    while !s.stopping() {
        // In this order: signing in may write a new gamertag to the file.
        let me = s.session.signed().map(|me| me.name);
        let account = s.look();
        let path = cursor.map_or_else(|| "/friends".to_string(), |c| format!("/friends?since={c}"));
        match s.session.call(Method::Get, &path, None, LONG_POLL) {
            // Somebody else signed in meanwhile: these are not their friends.
            Ok(_) if s.session.signed().map(|me| me.name) != me => cursor = None,
            Ok(answer) => {
                cursor = answer["cursor"].as_u64();
                let (friends, requests) = read_friends(&answer);
                s.update(|n| {
                    if n.account != account {
                        cursor = None;
                        return;
                    }
                    n.status = Status::Online;
                    n.name = me.ok();
                    n.friends = friends;
                    n.requests = requests;
                });
                s.rest(Duration::from_secs(if cursor.is_some() { 1 } else { 10 }));
            }
            Err(t) => {
                cursor = None;
                s.trouble(&t);
                // Signed out: the store is looked at again soon, so signing in in the Launcher shows here at once.
                s.rest(t.retry().min(Duration::from_secs(30)));
            }
        }
    }
}

fn read_friends(a: &Value) -> (Vec<Friend>, Vec<String>) {
    let name = |v: &Value| v["name"].as_str().map(|n| clean(n, 24)).filter(|n| !n.is_empty());
    let friends = a["friends"].as_array().into_iter().flatten().take(200).filter_map(|f| {
        let playing = f["state"] == "playing";
        let ours = playing && f["game"] == GAME && f["joinable"] == true;
        Some(Friend {
            name: name(f)?,
            online: playing || f["state"] == "online",
            playing: playing.then(|| clean(f["gameName"].as_str().or(f["game"].as_str()).unwrap_or("a game"), 32)),
            lobby: f["server"].as_str().filter(|_| ours).and_then(code_of),
        })
    });
    (friends.collect(), a["incoming"].as_array().into_iter().flatten().take(50).filter_map(name).collect())
}

/// An invitation's data: hex of the room code.
fn invite_data(code: &str) -> String {
    code.bytes().map(|b| format!("{b:02x}")).collect()
}

fn read_invite(hex: &str) -> Option<String> {
    if hex.len() > 64 || hex.len() % 2 != 0 || !hex.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> =
        (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()).collect();
    String::from_utf8(bytes?).ok().filter(|c| code_shaped(c))
}

struct Work<'a> {
    shared: &'a Shared,
    beholder: Beholder,
    http: Http,
    /// What was announced last, and when (also a try that failed).
    announced: Option<(Hosted, Instant)>,
    /// What friends were told, in which session, and when.
    activity: Option<(Option<Playing>, u64, Instant)>,
    invites_at: Option<Instant>,
    keys_at: Option<Instant>,
}

impl Work<'_> {
    fn run(&mut self, jobs: &Receiver<Job>) {
        loop {
            match jobs.recv_timeout(Duration::from_millis(250)) {
                Ok(j) => self.job(j),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            if self.shared.stopping() {
                break;
            }
            self.listing();
            self.shared.look();
            if self.shared.keys.take_missed() || self.keys_at.is_none_or(|t| Instant::now() >= t) {
                self.keys();
            }
            if lock(&self.shared.seen).status == Status::Online {
                self.activity();
                self.invites();
            }
        }
        if self.announced.is_some() {
            self.beholder.withdraw(unix_now());
        }
        self.shared.session.end();
    }

    fn job(&mut self, j: Job) {
        let s = self.shared;
        match j {
            Job::Lobbies => {
                let (list, error) = self.beholder.list().map_or_else(|e| (Vec::new(), Some(e)), |l| (l, None));
                s.update(|n| {
                    n.lobbies = list;
                    n.lobbies_error = error;
                    n.lobbies_at += 1;
                });
            }
            Job::Stats => {
                let seen = lock(&s.seen).clone();
                let Some(name) = seen.name.filter(|_| seen.records) else { return };
                let url = match s.servers.records() {
                    Ok(url) => url,
                    Err(why) => {
                        let words = match why {
                            Missing::NotKnown => "Records cannot be found yet: your races are kept",
                            Missing::NoneNamed => "Infinity has no records for this game yet",
                        };
                        return s.update(|n| n.stats = Some(Err(words.into())));
                    }
                };
                let r = self.http.send(Method::Get, &format!("{url}/v1/players/{}", segment(&name)), &[], None, QUICK);
                let stats = match r {
                    Ok(r) if r.ok() => serde_json::from_value(r.body).map_err(|e| e.to_string()),
                    Ok(r) if r.code() == "NO_PLAYER" => Ok(Stats { name, ..Stats::default() }),
                    Ok(r) => Err(r.code()),
                    Err(e) => Err(e),
                };
                if stats.is_err() {
                    s.servers.failed(&url);
                }
                let stats = stats.map_err(|e| {
                    log::warn!("infinity: record: {e}");
                    "Your record cannot be read right now.".to_string()
                });
                s.update(|n| n.stats = Some(stats));
            }
            Job::Invite { to, code } => {
                let body = json!({"to": [to], "data": invite_data(&code), "game": GAME});
                match s.session.call(Method::Post, "/invites", Some(&body), QUICK) {
                    Ok(a) if a["sent"].as_array().is_some_and(|v| !v.is_empty()) => {
                        s.notice(format!("Invitation sent to {to}"))
                    }
                    Ok(_) => s.notice(format!("{to} is not on your friends list")),
                    Err(t) => s.notice(words(&t)),
                }
            }
            Job::Accept(name) => {
                match s.session.call(Method::Post, &format!("/friends/{}/accept", segment(&name)), None, QUICK) {
                    Ok(_) => {
                        s.update(|n| n.requests.retain(|r| *r != name));
                        s.notice(format!("{name} is now your friend"));
                    }
                    Err(t) => s.notice(words(&t)),
                }
            }
        }
    }

    /// Keeps the public lobby listed while there is one.
    fn listing(&mut self) {
        let want = lock(&self.shared.wanted).hosted.clone();
        match (&want, &self.announced) {
            (None, None) => return,
            (None, Some(_)) => {
                self.announced = None;
                self.beholder.withdraw(unix_now());
                self.shared.update(|n| n.listed = None);
                return;
            }
            (Some(h), Some((was, at))) => {
                let due = if was == h { ANNOUNCE_EVERY } else { ANNOUNCE_GAP };
                if at.elapsed() < due {
                    return;
                }
            }
            (Some(_), None) => {}
        }
        let Some(h) = want else { return };
        let r = self.beholder.announce(&h, unix_now());
        self.announced = Some((h, Instant::now()));
        if lock(&self.shared.seen).listed.as_ref() != Some(&r) {
            self.shared.update(|n| n.listed = Some(r));
        }
    }

    fn keys(&mut self) {
        let wait = match self.shared.session.fetch_keys(&self.shared.keys) {
            Ok(()) => KEYS_EVERY,
            Err(e) => {
                log::warn!("infinity: keys: {e}");
                Duration::from_secs(30)
            }
        };
        self.keys_at = Some(Instant::now() + wait);
    }

    fn activity(&mut self) {
        let want = lock(&self.shared.wanted).playing.clone();
        let account = self.shared.look();
        let me = match self.shared.session.signed() {
            Ok(me) => me,
            // Signed out in the Launcher: it shows now, not when the friends' long answer comes.
            Err(t @ Trouble::SignedOut) => return self.shared.trouble(&t),
            // Another account than before, and it cannot sign in.
            Err(t) if lock(&self.shared.seen).name.is_none() => return self.shared.trouble(&t),
            Err(_) => return,
        };
        if lock(&self.shared.seen).name.as_deref() != Some(me.name.as_str()) {
            // Somebody else signed in there, or this player has a new gamertag.
            self.shared.update(|n| {
                if n.account == account {
                    n.name = Some(me.name.clone());
                }
            });
        }
        match &self.activity {
            Some((was, number, at)) if (*was == want && *number == me.number) || at.elapsed() < ACTIVITY_GAP => return,
            // Nothing was ever told: nothing to take back.
            None if want.is_none() => return,
            _ => {}
        }
        let r = match &want {
            Some(p) => {
                let body = json!({"game": GAME, "server": p.server, "joinable": p.joinable});
                self.shared.session.call(Method::Put, "/presence/activity", Some(&body), QUICK)
            }
            None => self.shared.session.call(Method::Delete, "/presence/activity", None, QUICK),
        };
        // A refusal is not repeated until something changes or the player signs in again.
        if let Err(t) = &r {
            log::warn!("infinity: activity: {}", words(t));
        }
        self.activity = Some((want, me.number, Instant::now()));
    }

    fn invites(&mut self) {
        let now = Instant::now();
        if self.invites_at.is_some_and(|t| now < t) {
            return;
        }
        let r = self.shared.session.call(Method::Get, &format!("/invites?game={GAME}"), None, QUICK);
        let new: Vec<Invite> = match &r {
            Ok(a) => a["invites"]
                .as_array()
                .into_iter()
                .flatten()
                .take(16)
                .filter_map(|i| {
                    let from = clean(i["from"].as_str()?, 24);
                    Some(Invite { from, code: read_invite(i["data"].as_str()?)?, until: now + INVITE_LASTS })
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        self.invites_at = Some(now + r.err().map_or(INVITES_EVERY, |t| t.retry().max(INVITES_EVERY)));
        let old = lock(&self.shared.seen).invites.iter().any(|i| i.until <= now);
        if new.is_empty() && !old {
            return;
        }
        for i in &new {
            self.shared.notice(format!("{} invites you to a lobby (Online: Invitations)", i.from));
        }
        self.shared.update(|n| {
            n.invites.retain(|i| i.until > now && !new.iter().any(|x| x.from == i.from));
            n.invites.extend(new);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::{ann, serve};
    use crate::token::{server_of, test_issuer::Issuer};

    fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const CODE: &str = "R7KQ-2XMB-T4A";

    #[test]
    fn invitations_carry_a_room_code_and_nothing_else() {
        assert_eq!(read_invite(&invite_data(CODE)).as_deref(), Some(CODE));
        for bad in ["", "zz", "4", "00", &"41".repeat(40), "é0"] {
            assert_eq!(read_invite(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_friend_s_lobby_is_joinable_only_in_this_game() {
        let f = |game: &str, joinable: bool, server: String| json!({"name": "Bob", "state": "playing", "game": game, "server": server, "joinable": joinable});
        let lobby = |v: Value| read_friends(&json!({"friends": [v], "incoming": [{"name": "Cid"}]})).0.remove(0).lobby;
        assert_eq!(lobby(f(GAME, true, server_of(CODE))).as_deref(), Some(CODE));
        assert_eq!(lobby(f(GAME, false, server_of(CODE))), None);
        assert_eq!(lobby(f("mkwmp", true, server_of(CODE))), None);
        assert_eq!(lobby(f(GAME, true, "https://play.example.net".into())), None);
        assert_eq!(read_friends(&json!({"incoming": [{"name": "Cid"}]})).1, ["Cid"]);
    }

    /// One made-up service for both: the player is signed in, a lobby is listed, friends are told, an invitation comes,
    /// and the end takes it all back.
    #[test]
    fn a_session_from_start_to_end() {
        let given = AtomicBool::new(false);
        let (url, seen) = serve(Arc::new(move |s| {
            let keys = Issuer::new("http://x", 1).keys();
            match s.line.split('?').next().unwrap() {
                "POST /identity/v1/presence" => (200, json!({"token": "t", "name": "Ann"}), ""),
                "GET /identity/v1/friends" => {
                    if s.line.contains("since") {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                    (200, json!({"friends": [{"name": "Bob", "state": "online"}], "incoming": [], "cursor": 5}), "")
                }
                "GET /identity/v1/invites" if !given.swap(true, Ordering::SeqCst) => {
                    (200, json!({"invites": [{"from": "Bob", "data": invite_data(CODE), "at": 1}]}), "")
                }
                "GET /identity/v1/invites" => (200, json!({"invites": []}), ""),
                "POST /identity/v1/invites" => (200, json!({"sent": ["Bob"]}), ""),
                "GET /identity/v1/keys" => (200, keys, ""),
                "GET /v2/overbright/listings" => (
                    200,
                    json!({"items": [{"id": "z", "name": "Cid's lobby", "version": "1", "players": 1, "capacity": 8, "meta": {"code": CODE}}]}),
                    "",
                ),
                "POST /v2/overbright/announce" => (200, json!({"id": "x"}), ""),
                _ => (204, Value::Null, ""),
            }
        }));
        let cfg = Config {
            identity: url.clone(),
            beholder: url.clone(),
            version: "1".into(),
            records: None,
            record: false,
            records_file: None,
            servers_file: None,
        };
        let s = Service::start_with(&cfg, Http::default(), ann(&url)).unwrap();
        until("online", || s.snapshot().status == Status::Online);
        let n = s.snapshot();
        assert_eq!((n.name.as_deref(), n.friends[0].name.as_str(), n.friends[0].online), (Some("Ann"), "Bob", true));
        until("the invitation", || s.snapshot().invites.iter().any(|i| i.from == "Bob" && i.code == CODE));
        assert!(s.take_notices().iter().any(|t| t.contains("Bob invites you")));
        s.refresh_lobbies();
        until("the list", || s.snapshot().lobbies_at == 1);
        assert_eq!(s.snapshot().lobbies[0].name, "Cid's lobby");
        until("the keys", || !s.papers().keyring().is_empty());
        s.set_hosted(Some(Hosted {
            name: "Ann's lobby".into(),
            players: 1,
            capacity: 8,
            code: CODE.into(),
            racing: false,
            addresses: vec!["192.0.2.1:5".parse().unwrap()],
        }));
        s.set_playing(Some(Playing { server: server_of(CODE), joinable: true }));
        s.invite("Bob", CODE);
        until("listed", || s.snapshot().listed == Some(Ok(())));
        let saw = |line: &str| seen.lock().unwrap().iter().filter(|x| x.line == line).count();
        until("told", || saw("PUT /identity/v1/presence/activity") == 1 && saw("POST /identity/v1/invites") == 1);
        drop(s);
        assert_eq!((saw("POST /v2/overbright/withdraw"), saw("DELETE /identity/v1/presence")), (1, 1));
        assert_eq!(saw("POST /identity/v1/presence"), 1, "one sign-in");
    }

    /// While the list does not say where the records server is, races wait in the file, over a new start too. They are
    /// sent once it says, and the player is told how it stands.
    #[test]
    fn races_wait_until_the_list_names_the_server() {
        let taken = Arc::new(Mutex::new(Vec::<Value>::new()));
        let to = taken.clone();
        let (records, _) = serve(Arc::new(move |s| match s.line.as_str() {
            "POST /v1/events" => {
                let b: Value = serde_json::from_slice(&s.body).unwrap();
                lock(&to).extend(b["events"].as_array().unwrap().clone());
                (200, json!({"taken": 1}), "")
            }
            "GET /v1/health" => (200, json!({"ok": true, "meeting": 27021}), ""),
            _ => (200, json!(Stats { name: "Ann".into(), races: 2, ..Stats::default() }), ""),
        }));
        // As the network is today: no `records` key.
        let list = Arc::new(Mutex::new(json!({"items": []})));
        let says = list.clone();
        let (url, _) = serve(Arc::new(move |s| match s.line.split('?').next().unwrap() {
            "POST /identity/v1/presence" => (200, json!({"token": "t", "name": "Ann"}), ""),
            "POST /identity/v1/tokens" => (200, json!({"token": "nplnid1.a.b", "name": "Ann"}), ""),
            "GET /identity/v1/friends" => (200, json!({"friends": [], "incoming": []}), ""),
            "GET /v2/overbright/listings" => (200, lock(&says).clone(), ""),
            _ => (200, json!({}), ""),
        }));
        let file = std::env::temp_dir().join(format!("ob-records-wait-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let cfg = Config {
            identity: url.clone(),
            beholder: url.clone(),
            version: "1".into(),
            records: None,
            record: true,
            records_file: Some(file.clone()),
            servers_file: None,
        };
        let start = || {
            let s = Service::start_with(&cfg, Http::default(), ann(&url)).unwrap();
            until("online", || s.snapshot().name.is_some());
            s
        };
        let race = |s: &Service| s.record("Ann", |_| records::test_race(None, "Ann", &[]).what);
        let waiting = || {
            let read = std::fs::read(&file).unwrap_or_default();
            serde_json::from_slice::<Vec<Value>>(&read).map_or(0, |v| v.len())
        };
        let page = |s: &Service| {
            s.refresh_stats();
            until("the page", || s.snapshot().stats.is_some());
            s.snapshot().stats.unwrap()
        };
        let s = start();
        race(&s);
        until("the first race kept", || waiting() == 1);
        assert_eq!(page(&s), Err("Records cannot be found yet: your races are kept".into()));
        assert!(s.papers().meeting().unwrap_err().contains("Try again in a minute"));
        drop(s);
        // A new start, and a list that says there is none: that is no reason to throw a race away either.
        *lock(&list) = json!({"items": [], "records": ""});
        let s = start();
        race(&s);
        until("the second race kept", || waiting() == 2);
        assert_eq!(page(&s), Err("Infinity has no records for this game yet".into()));
        drop(s);
        // The key is missing again, and comes while the game runs.
        *lock(&list) = json!({"items": []});
        let s = start();
        assert!(page(&s).is_err());
        assert_eq!((waiting(), lock(&taken).len()), (2, 0));
        *lock(&list) = json!({"items": [], "records": records});
        let end = Instant::now() + Duration::from_secs(30);
        while lock(&taken).len() < 2 {
            assert!(Instant::now() < end, "sent");
            std::thread::sleep(Duration::from_millis(50));
        }
        until("nothing waits", || waiting() == 0);
        assert_eq!(page(&s).map(|s| s.races), Ok(2));
        assert_eq!(s.papers().meeting().as_deref(), Ok("127.0.0.1:27021"));
        drop(s);
        std::fs::remove_file(&file).unwrap();
    }

    /// Another account in the Launcher is seen at once, also one that cannot sign in: nothing is left of the one before.
    #[test]
    fn another_account_is_noticed_even_when_it_cannot_sign_in() {
        let (url, _seen) = serve(Arc::new(|s| {
            let bob = String::from_utf8_lossy(&s.body).contains("Bob");
            match s.line.split('?').next().unwrap() {
                "POST /identity/v1/presence" if bob => (401, json!({"error": {"code": "PIN_WRONG"}}), ""),
                "POST /identity/v1/presence" => (200, json!({"token": "t", "name": "Ann"}), ""),
                "GET /identity/v1/friends" => (200, json!({"friends": [{"name": "Eve"}], "incoming": []}), ""),
                "GET /identity/v1/keys" => (200, Issuer::new("http://x", 1).keys(), ""),
                _ => (200, json!({}), ""),
            }
        }));
        let cfg = Config {
            identity: url.clone(),
            beholder: url.clone(),
            version: "1".into(),
            records: None,
            record: false,
            records_file: None,
            servers_file: None,
        };
        let s = Service::start_with(&cfg, Http::default(), ann(&url)).unwrap();
        until("online", || s.snapshot().name.is_some());
        let papers = s.papers();
        let who = papers.who().unwrap();
        assert_eq!((who.name.as_str(), who.other(&s.snapshot()), papers.other_than(&who)), ("Ann", None, None));
        s.sign_in_as("Bob", "654321").unwrap();
        until("Bob's account", || who.other(&s.snapshot()) == Some("Bob"));
        until("the refusal", || matches!(s.snapshot().status, Status::Problem(_)));
        let n = s.snapshot();
        assert!(n.name.is_none() && n.friends.is_empty(), "{n:?}");
        assert_eq!(papers.other_than(&who).as_deref(), Some("Bob"));
        assert!(papers.who().is_err());
        s.sign_in_as("Ann", "123456").unwrap();
        until("Ann again", || who.other(&s.snapshot()).is_none());
    }
}
