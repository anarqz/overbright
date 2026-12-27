//! The player's session at the Identity Provider: the Infinity SDK's ([`infinity::session`]), with the account the
//! Infinity Launcher signed in. Here is only what this game adds: its App ID, its words, and its lobbies' passes.
use crate::http::{Http, Method, QUICK};
use infinity::account::{self, Account, Secret};
use infinity::app::AppKey;
pub use infinity::session::{Signed, Trouble};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Why a call did not work, for the player. The sign-in is the Launcher's, so its words send them there.
pub fn words(t: &Trouble) -> String {
    match t {
        Trouble::SignedOut => "Sign in to Infinity in the Infinity Launcher first.".into(),
        Trouble::Refused { code, .. } => match code.as_str() {
            "PIN_WRONG" | "PROFILE_NOT_FOUND" | "PRESENCE_NOT_FOUND" => {
                "Your Infinity sign-in is no longer valid. Sign in again in the Infinity Launcher.".into()
            }
            "PRIVACY_REQUIRED" => "Accept the Infinity privacy policy in the Infinity Launcher first.".into(),
            "ACCOUNT_UNREADABLE" => {
                "The Infinity sign-in on this device cannot be read. Sign in again in the Infinity Launcher.".into()
            }
            _ => t.words(),
        },
        Trouble::Unreachable { .. } => t.words(),
    }
}

/// A folder with one made-up account in it, gone with it (tests).
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub struct Session {
    sdk: infinity::session::Session,
    /// The network makes out no pass for a lobby of this game when it is told the game: asked without from then on.
    unnamed: AtomicBool,
    own: Option<Folder>,
}

impl Session {
    /// The player this device is signed in as.
    pub fn new(http: Http, identity: &str) -> Result<Session, String> {
        Self::at(http, identity, None)
    }

    /// Tests (the game's too): the player with this name and PIN, whoever is signed in on this device.
    pub(crate) fn of(http: Http, identity: &str, name: &str, pin: &str) -> Result<Session, String> {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let n = NUMBER.fetch_add(1, Ordering::Relaxed);
        let own = Folder(std::env::temp_dir().join(format!("ob-infinity-account-{}-{n}", std::process::id())));
        std::fs::create_dir_all(&own.0).map_err(|e| e.to_string())?;
        let s = Self::at(http, identity, Some(own))?;
        s.sign_in_as(name, pin)?;
        Ok(s)
    }

    /// Tests: somebody else signs in, as the Launcher does it. Only for a session [`Session::of`] made.
    pub(crate) fn sign_in_as(&self, name: &str, pin: &str) -> Result<(), String> {
        let own = self.own.as_ref().ok_or("this session is the device's")?;
        let who = Account { name: name.into(), secret: Secret::new(pin) };
        account::put(&own.0.join(account::FILE), self.sdk.identity(), &who, false)
    }

    fn at(http: Http, identity: &str, own: Option<Folder>) -> Result<Session, String> {
        let log = infinity::Log::new(|line| log::info!("infinity: {}", crate::token::without_rooms(line)));
        let folder = own.as_ref().map(|f| f.0.clone());
        let sdk = infinity::session::Session::new(log, http, identity, AppKey::read(crate::APP)?, folder);
        Ok(Session { sdk, unnamed: AtomicBool::new(false), own })
    }

    /// The session, signed in now when there is none.
    pub fn signed(&self) -> Result<Signed, Trouble> {
        self.sdk.signed()
    }

    /// The gamertag the Launcher's file has now, whether it can sign in or not. Asks nobody.
    pub fn account(&self) -> Option<String> {
        self.sdk.name()
    }

    /// A request of the signed-in player; signs in (again) when needed. The answer, when it worked.
    pub fn call(&self, method: Method, path: &str, body: Option<&Value>, wait: Duration) -> Result<Value, Trouble> {
        self.sdk.call(method, path, body, wait)
    }

    /// A pass for this game's server at `address`.
    pub fn token_for(&self, address: &str) -> Result<String, Trouble> {
        self.sdk.token_for(address)
    }

    /// A pass that tells the lobby at `audience` who this player is. One that names the game is good in no other. A
    /// network that knows the game but not its lobbies' addresses gives one without, as every release up to 0.17.0 asks
    /// for: a lobby takes both.
    pub fn token_for_lobby(&self, audience: &str) -> Result<String, Trouble> {
        if !self.unnamed.load(Ordering::Relaxed) {
            match self.sdk.token_for(audience) {
                Err(Trouble::Refused { code, .. }) if code == "SERVER_NOT_REGISTERED" => {
                    self.unnamed.store(true, Ordering::Relaxed);
                }
                given => return given,
            }
        }
        let a = self.call(Method::Post, "/tokens", Some(&json!({"aud": audience})), QUICK)?;
        let none = || Trouble::Refused { code: "NO_TOKEN".into(), retry: Duration::from_secs(60) };
        a["token"].as_str().map(Into::into).ok_or_else(none)
    }

    /// Fills `ring` with the Identity Provider's public keys (no sign-in needed).
    pub fn fetch_keys(&self, ring: &crate::token::Keyring) -> Result<(), String> {
        ring.fill(&self.sdk.keys()?)
    }

    /// The game ends: offline at once, instead of when the session runs out.
    pub fn end(&self) {
        self.sdk.end();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    /// What a made-up service saw: the method and path, the headers (lower case), the body.
    #[derive(Clone, Debug)]
    pub(crate) struct Seen {
        pub line: String,
        pub head: String,
        pub body: Vec<u8>,
    }

    type Answer = dyn Fn(&Seen) -> (u16, Value, &'static str) + Send + Sync;

    /// A made-up service on this computer: `answer` gives the status, the JSON and more header lines.
    pub(crate) fn serve(answer: Arc<Answer>) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (answer, log) = (answer.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut line = String::new();
                        if r.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut head = String::new();
                        loop {
                            let mut h = String::new();
                            if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                                break;
                            }
                            head.push_str(&h);
                        }
                        let len = head
                            .lines()
                            .filter_map(|h| h.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .map_or(0, |(_, v)| v.trim().parse().unwrap());
                        let mut body = vec![0; len];
                        r.read_exact(&mut body).unwrap();
                        let s = Seen { line: line.trim().trim_end_matches(" HTTP/1.1").into(), head, body };
                        let (status, json, more) = answer(&s);
                        log.lock().unwrap().push(s);
                        let body = if status == 204 { String::new() } else { json.to_string() };
                        let _ = write!(c, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{more}\r\n{body}", body.len());
                    }
                });
            }
        });
        (url, seen)
    }

    pub(crate) fn ann(url: &str) -> Session {
        Session::of(Http::default(), url, "ann", "123456").unwrap()
    }

    fn count(seen: &Mutex<Vec<Seen>>, line: &str) -> usize {
        seen.lock().unwrap().iter().filter(|s| s.line == line).count()
    }

    #[test]
    fn one_sign_in_serves_every_call_until_a_401() {
        let expired = Arc::new(AtomicBool::new(false));
        let gone = expired.clone();
        let (url, seen) = serve(Arc::new(move |s| match s.line.as_str() {
            "POST /identity/v1/presence" => (200, json!({"token": "t", "name": "Ann"}), ""),
            _ if gone.swap(false, Ordering::SeqCst) => (401, json!({"error": {"code": "PRESENCE_NOT_FOUND"}}), ""),
            _ => (200, json!({"token": "nplnid1.a.b", "name": "Ann"}), ""),
        }));
        let s = ann(&url);
        assert_eq!(s.token_for_lobby("https://x.overbright.invalid").unwrap(), "nplnid1.a.b");
        s.token_for_lobby("https://x.overbright.invalid").unwrap();
        assert_eq!(count(&seen, "POST /identity/v1/presence"), 1);
        expired.store(true, Ordering::SeqCst);
        s.token_for_lobby("https://x.overbright.invalid").unwrap();
        assert_eq!(count(&seen, "POST /identity/v1/presence"), 2, "signed in again once");
        let me = s.signed().unwrap();
        assert_eq!((me.number, me.name.as_str()), (2, "Ann"));
        s.end();
        assert_eq!(count(&seen, "DELETE /identity/v1/presence"), 1);
    }

    /// The network with apps: it is told the game, and gives a lobby's pass without when it does not know the address.
    #[test]
    fn a_lobby_s_pass_names_the_game_where_it_may() {
        let ask = |knows: bool| {
            let (url, seen) = serve(Arc::new(move |s| {
                let b: Value = serde_json::from_slice(&s.body).unwrap_or(Value::Null);
                match s.line.as_str() {
                    "POST /identity/v1/presence" => {
                        (200, json!({"token": "t", "name": "Ann", "uid": "u-ann", "apps": true}), "")
                    }
                    _ if b["game"].is_null() => (200, json!({"token": "without"}), ""),
                    _ if knows && b["game"] == crate::GAME && b["appKey"] == crate::APP => {
                        (200, json!({"token": "with"}), "")
                    }
                    _ => (403, json!({"error": {"code": "SERVER_NOT_REGISTERED"}}), ""),
                }
            }));
            let s = ann(&url);
            let got: Vec<String> = (0..2).map(|_| s.token_for_lobby("https://x.overbright.invalid").unwrap()).collect();
            // The records server is told the game, or it is no server of this game.
            assert_eq!(s.token_for("https://records.example.net").is_ok(), knows);
            (got, count(&seen, "POST /identity/v1/tokens"))
        };
        assert_eq!(ask(true), (vec!["with".to_string(); 2], 3));
        assert_eq!(ask(false), (vec!["without".to_string(); 2], 4), "refused once, not at every lobby");
    }

    #[test]
    fn a_refused_sign_in_is_left_alone_and_sends_the_player_to_the_launcher() {
        let (url, seen) = serve(Arc::new(|_| (401, json!({"error": {"code": "PIN_WRONG"}}), "")));
        let s = ann(&url);
        for _ in 0..3 {
            let t = s.signed().err().unwrap();
            assert_eq!(t, Trouble::Refused { code: "PIN_WRONG".into(), retry: Duration::from_secs(900) });
            assert!(words(&t).contains("Infinity Launcher"));
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "asked once");
        assert!(words(&Trouble::SignedOut).contains("Infinity Launcher"));
        let banned = Trouble::Refused { code: "BANNED".into(), retry: Duration::ZERO };
        assert_eq!(words(&banned), banned.words());
    }
}
