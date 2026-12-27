//! Where this game's servers are. None is built in: Beholder's list of the game names the records server (`records` in
//! its answer), and that server says at which UDP port of its machine lobbies are met (`meeting` in `/v1/health`).
//!
//! What they said last is kept in a file, for when one of them does not answer. It is never used before the list was
//! asked, and the list's word takes its place.
use crate::GAME;
use crate::http::{Http, Method, QUICK, Reply, is_local};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long an address is good before the list is asked again: the server may have moved.
const KNOWN_FOR: Duration = Duration::from_secs(600);
/// The first wait after no answer; it doubles up to [`MOST`], which is also the wait after "there is none", and the least
/// time between the two such answers that make the game forget the address it has.
const FIRST: Duration = Duration::from_secs(5);
const MOST: Duration = Duration::from_secs(60);
/// How long an answer is waited for when there is a kept one to go on with.
const SPARE: Duration = Duration::from_secs(5);

/// Why there is no address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Missing {
    /// The list could not be asked, or does not say.
    #[default]
    NotKnown,
    /// Beholder's own word: the game has none.
    NoneNamed,
}

/// What the list and the server it names said last.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    records: String,
    /// The meeting server's port, once that server told it.
    #[serde(default)]
    meeting: Option<u16>,
}

#[derive(Default)]
struct Found {
    /// It stays when the list is away or does not say.
    known: Option<Known>,
    missing: Missing,
    /// Since when the list says that there is none, and nothing else.
    none_since: Option<Instant>,
    /// The list is asked again then.
    next: Option<Instant>,
    misses: u32,
}

pub(crate) struct Servers {
    http: Http,
    /// The address somebody typed, which the list does not change.
    given: Option<String>,
    list: String,
    /// What was known, by the list that said it: another network's is none of this one's.
    file: Option<PathBuf>,
    found: Mutex<Found>,
}

fn bare(url: &str) -> String {
    url.trim().trim_end_matches('/').into()
}

/// The host in `https://host[:port]`.
fn host(url: &str) -> &str {
    let at = url.split_once("://").map_or(url, |x| x.1).split('/').next().unwrap_or_default();
    match at.rsplit_once(':') {
        // Not the end of an IPv6 address.
        Some((host, port)) if !port.contains(']') => host,
        _ => at,
    }
}

/// Some time from 5 to 60 seconds: not every game asks at once when a server goes away.
fn some_time() -> Duration {
    let mut b = [0u8];
    let _ = ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut b);
    FIRST + (MOST - FIRST) * u32::from(b[0]) / 255
}

impl Servers {
    /// `given`: an address somebody typed. Nothing is read from `file` then, nor written.
    pub(crate) fn new(http: Http, beholder: &str, given: Option<&str>, file: Option<PathBuf>) -> Servers {
        let list = format!("{}/v2/{GAME}/listings", bare(beholder));
        let file = file.filter(|_| given.is_none());
        let s = Servers { http, given: given.map(bare), list, file, found: Mutex::default() };
        // By the same rules as an address in the list: anything may be in a file.
        let known = s.read().remove(&s.list).filter(|k| s.good(&k.records));
        s.found().known = known.map(|k| Known { meeting: k.meeting.filter(|p| *p != 0), ..k });
        s
    }

    fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn read(&self) -> BTreeMap<String, Known> {
        let bytes = self.file.as_ref().and_then(|f| std::fs::read(f).ok()).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Notes what is known now, for the next start too.
    fn note(&self, f: &mut Found, known: Option<Known>) {
        if f.known == known {
            return;
        }
        f.known = known.clone();
        let Some(file) = &self.file else { return };
        let mut all = self.read();
        match known {
            Some(k) => all.insert(self.list.clone(), k),
            None => all.remove(&self.list),
        };
        if let Err(e) = crate::replace(file, &serde_json::to_vec(&all).unwrap_or_default()) {
            log::warn!("infinity: where the servers are is not kept: {e}");
        }
    }

    /// The server at `address` did not do what it is there for: it may have moved, so the list is asked soon.
    pub(crate) fn failed(&self, address: &str) {
        let mut f = self.found();
        if f.known.as_ref().is_some_and(|k| k.records == address) {
            let soon = Instant::now() + some_time();
            f.next = f.next.map(|t| t.min(soon));
        }
    }

    /// The records server's address, `https://host[:port]`. Waits for the network when the list is to be asked.
    pub(crate) fn records(&self) -> Result<String, Missing> {
        self.records_at(Instant::now())
    }

    fn records_at(&self, now: Instant) -> Result<String, Missing> {
        if let Some(a) = &self.given {
            return Ok(a.clone());
        }
        // Held while the list is asked: whoever else wants to know waits for the same answer.
        let mut f = self.found();
        if f.next.is_none_or(|t| t <= now) {
            f.next = Some(now + self.ask(&mut f, now));
        }
        f.known.as_ref().map(|k| k.records.clone()).ok_or(f.missing)
    }

    /// How long the answer will do.
    fn ask(&self, f: &mut Found, now: Instant) -> Duration {
        let none_since = f.none_since.take();
        let answer = self.http.send(Method::Get, &self.list, &[], None, if f.known.is_some() { SPARE } else { QUICK });
        // Not everything that answers is Beholder, and an older one knows nothing of records servers.
        let says = |r: &Reply| r.ok() && r.body["records"].is_string() || r.status == 404 && r.code() == "UNKNOWN_GAME";
        let asked_to_wait = match answer {
            Ok(r) if says(&r) => {
                f.misses = 0;
                let named = r.body["records"].as_str().map(|a| bare(a).to_ascii_lowercase()).filter(|a| self.good(a));
                if let Some(a) = named {
                    if f.known.as_ref().is_none_or(|k| k.records != a) {
                        log::info!("infinity: the list names the records server {a}");
                        self.note(f, Some(Known { records: a, meeting: None }));
                    }
                    return KNOWN_FOR;
                }
                // Its word that there is none counts when it says so again a minute later: said once, by mistake, it would
                // close every lobby. Anything else says nothing of the address before.
                if r.body["records"].as_str().is_some_and(|a| a.trim().is_empty()) {
                    let since = none_since.unwrap_or(now);
                    f.none_since = Some(since);
                    if now.saturating_duration_since(since) >= MOST {
                        self.note(f, None);
                    }
                }
                if f.missing != Missing::NoneNamed {
                    log::warn!("infinity: the list names no records server for this game");
                }
                f.missing = Missing::NoneNamed;
                return MOST;
            }
            Ok(r) => {
                log::warn!("infinity: the list does not say where the records server is ({})", r.status);
                r.retry_after
            }
            Err(e) => {
                log::warn!("infinity: where the records server is: {e}");
                None
            }
        };
        f.missing = Missing::NotKnown;
        let wait = asked_to_wait.unwrap_or(FIRST * (1 << f.misses.min(4))).clamp(FIRST, MOST);
        f.misses += 1;
        wait
    }

    /// `https://host[:port]`; on a network of this computer alone, `http` too.
    fn good(&self, a: &str) -> bool {
        let plain = a.strip_prefix("http://").filter(|_| is_local(&self.list) && is_local(a));
        let rest = a.strip_prefix("https://").or(plain).unwrap_or_default();
        (1..=200).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_alphanumeric() || ".-:[]".contains(c))
    }

    /// The meeting server as `HOST:PORT`, or why there is none, for the player. Waits for the network.
    pub(crate) fn meeting(&self) -> Result<String, String> {
        let url = self.records().map_err(|m| match m {
            Missing::NotKnown => {
                "Lobbies cannot be made or joined yet: Infinity does not say where they meet. Try again in a minute."
            }
            Missing::NoneNamed => "Lobbies are not available yet: Infinity has no meeting server for this game.",
        })?;
        let kept = self.found().known.as_ref().filter(|k| k.records == url).and_then(|k| k.meeting);
        let wait = if kept.is_some() { SPARE } else { QUICK };
        let port = match self.http.send(Method::Get, &format!("{url}/v1/health"), &[], None, wait) {
            // One that tells no port says nothing of the one before: an older program does not tell it.
            Ok(r) if r.ok() && r.body["ok"] == true => {
                r.body["meeting"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0)
            }
            r => {
                log::warn!("infinity: the meeting server's port: {}", r.map_or_else(|e| e, |r| r.code()));
                self.failed(&url);
                None
            }
        };
        if port.is_some() {
            let mut f = self.found();
            // The list may have named another meanwhile.
            if f.known.as_ref().is_some_and(|k| k.records == url) {
                self.note(&mut f, Some(Known { records: url.clone(), meeting: port }));
            }
        }
        let port = port.or(kept).ok_or_else(|| {
            log::warn!("infinity: {url} names no meeting server");
            "The meeting server cannot be found right now: lobbies cannot be made or joined.".to_string()
        })?;
        Ok(format!("{}:{port}", host(&url)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::serve;
    use serde_json::{Value, json};
    use std::sync::Arc;

    type Said = (u16, Value, &'static str);

    #[test]
    fn the_list_says_where_the_records_server_is() {
        let says: Arc<Mutex<Said>> = Arc::new(Mutex::new((200, Value::Null, "")));
        let it = says.clone();
        let (url, seen) = serve(Arc::new(move |_| it.lock().unwrap().clone()));
        let s = Servers::new(Http::default(), &format!("{url}/"), None, None);
        let start = Instant::now();
        let at = |secs, said: Said| {
            *says.lock().unwrap() = said;
            s.records_at(start + Duration::from_secs(secs))
        };
        let named = |a: &str| (200, json!({"items": [], "records": a}), "");
        let (not_known, none) = (Err(Missing::NotKnown), Err(Missing::NoneNamed));
        // A Beholder from before the key, one that is away, something else that answers.
        assert_eq!(at(0, (200, json!({"game": "overbright", "items": []}), "")), not_known);
        assert_eq!(at(4, named("https://records.example.net")), not_known, "asked a moment ago");
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(seen.lock().unwrap()[0].line, "GET /v2/overbright/listings");
        assert_eq!(at(5, (503, Value::Null, "Retry-After: 900\r\n")), not_known);
        assert_eq!(at(64, named("")), not_known, "a minute at the most");
        assert_eq!(at(65, (404, Value::Null, "")), not_known);
        assert_eq!(at(85, (200, json!("Welcome"), "")), not_known);
        // Its own word that there is none, and an address that is none.
        assert_eq!(at(125, named("")), none);
        assert_eq!(at(185, (404, json!({"error": {"code": "UNKNOWN_GAME"}}), "")), none);
        let long = format!("https://{}", "a".repeat(201));
        let mut now = 245;
        for a in
            ["http://records.example.net", "https://", "https://a/b", "https://a?b", "https://a@b", "ftp://a", &long]
        {
            assert_eq!(at(now, named(a)), none, "{a}");
            now += 60;
        }
        let one = Ok("https://records.example.net:8443".to_string());
        assert_eq!(at(now, named("https://Records.example.net:8443/")), one);
        // It stays until the list names another.
        assert_eq!(at(now + 599, named("https://new.example.net")), one);
        assert_eq!(at(now + 600, (503, Value::Null, "")), one);
        assert_eq!(at(now + 660, (200, json!({"items": []}), "")), one);
        assert_eq!(at(now + 720, (404, json!({"error": {"code": "UNKNOWN_GAME"}}), "")), one);
        assert_eq!(at(now + 780, named("http://odd.example.net")), one);
        assert_eq!(at(now + 840, named("https://new.example.net")), Ok("https://new.example.net".into()));
        // "There is none" counts when it is said twice in a row, a minute apart.
        let new = Ok("https://new.example.net".to_string());
        assert_eq!(at(now + 1440, named("")), new, "once may be a mistake");
        assert_eq!(at(now + 1500, named("https://new.example.net")), new, "and was one");
        assert_eq!(at(now + 2100, named("")), new);
        assert_eq!(at(now + 2160, (503, Value::Null, "")), new);
        assert_eq!(at(now + 2220, named("")), new, "not in a row");
        // Asked sooner because the server failed: too soon to count, and no new beginning.
        s.found().next = None;
        assert_eq!(at(now + 2250, named("")), new);
        assert_eq!(at(now + 2310, named("")), none);
        assert_eq!(at(now + 2370, named("https://new.example.net")), new);
    }

    #[test]
    fn plain_http_is_for_a_network_of_this_computer() {
        let s = |beholder: &str| Servers::new(Http::default(), beholder, None, None);
        assert!(s("http://127.0.0.1:7190").good("http://127.0.0.1:7300"));
        assert!(!s("http://127.0.0.1:7190").good("http://203.0.113.5:7300"));
        assert!(!s(crate::BEHOLDER).good("http://127.0.0.1:7300"));
    }

    #[test]
    fn a_typed_address_is_asked_of_nobody() {
        let s = Servers::new(Http::default(), "http://127.0.0.1:9", Some(" https://records.example.net/ "), None);
        assert_eq!(s.records(), Ok("https://records.example.net".into()));
    }

    #[test]
    fn the_records_server_says_where_lobbies_meet() {
        for (url, name) in [
            ("https://a.example", "a.example"),
            ("https://a.example:8443", "a.example"),
            ("http://127.0.0.1:7300", "127.0.0.1"),
            ("https://[2001:db8::5]", "[2001:db8::5]"),
            ("https://[2001:db8::5]:8443", "[2001:db8::5]"),
        ] {
            assert_eq!(host(url), name);
        }
        let ask = |list: Value, health: Said| {
            let (url, _) = serve(Arc::new(move |s| match s.line.as_str() {
                "GET /v1/health" => health.clone(),
                _ => {
                    // This same made-up service is the records server.
                    let me = s.head.lines().find_map(|h| h.strip_prefix("Host: ")).unwrap().trim().to_string();
                    let here = json!({"items": [], "records": format!("http://{me}")});
                    (200, if list == "here" { here } else { list.clone() }, "")
                }
            }));
            Servers::new(Http::default(), &url, None, None).meeting()
        };
        let health = |v: Value| (200, v, "");
        assert_eq!(ask(json!("here"), health(json!({"ok": true, "meeting": 27021}))), Ok("127.0.0.1:27021".into()));
        // An ob-records from before it said so, one without a meeting server, one that is away.
        for h in [
            health(json!({"ok": true})),
            health(json!({"ok": true, "meeting": 0})),
            health(json!({"ok": true, "meeting": 70000})),
            health(json!({"meeting": 27021})),
            (503, Value::Null, ""),
        ] {
            assert!(ask(json!("here"), h).unwrap_err().contains("cannot be found right now"));
        }
        let fine = || health(json!({"ok": true, "meeting": 27021}));
        assert!(ask(json!({"items": []}), fine()).unwrap_err().contains("Try again in a minute"));
        assert!(
            ask(json!({"items": [], "records": ""}), fine()).unwrap_err().contains("no meeting server for this game")
        );
    }

    /// A made-up Beholder or records server that can go away.
    type Says = Arc<Mutex<Said>>;
    fn away() -> Said {
        (503, Value::Null, "")
    }
    fn one(first: Said) -> (String, Says) {
        let says: Says = Arc::new(Mutex::new(first));
        let it = says.clone();
        (serve(Arc::new(move |_| it.lock().unwrap().clone())).0, says)
    }
    fn names(a: &str) -> Said {
        (200, json!({"items": [], "records": a}), "")
    }
    fn meets(port: u16) -> Said {
        (200, json!({"ok": true, "meeting": port}), "")
    }
    fn file(name: &str) -> PathBuf {
        let f = std::env::temp_dir().join(format!("ob-servers-{}-{name}.json", std::process::id()));
        let _ = std::fs::remove_file(&f);
        f
    }

    #[test]
    fn what_was_known_is_there_when_nobody_answers() {
        let (records, health) = one(meets(27021));
        let (beholder, list) = one(names(&records));
        let f = file("kept");
        let start = || Servers::new(Http::default(), &beholder, None, Some(f.clone()));
        let say = |of: &Says, what: Said| *of.lock().unwrap() = what;
        assert_eq!(start().meeting().as_deref(), Ok("127.0.0.1:27021"));
        // The next start: the list is silent, and the server after it.
        say(&list, away());
        assert_eq!(start().records(), Ok(records.clone()));
        say(&health, away());
        assert_eq!(start().meeting().as_deref(), Ok("127.0.0.1:27021"));
        // A server that tells no port, as an older program: the last one is as good as before.
        say(&health, (200, json!({"ok": true}), ""));
        assert_eq!(start().meeting().as_deref(), Ok("127.0.0.1:27021"));
        say(&health, meets(27030));
        assert_eq!(start().meeting().as_deref(), Ok("127.0.0.1:27030"));
        say(&health, away());
        assert_eq!(start().meeting().as_deref(), Ok("127.0.0.1:27030"), "the new one was kept");
        // Another network's list knows nothing of it, nor does it take its place.
        let (other, _) = one(away());
        assert_eq!(Servers::new(Http::default(), &other, None, Some(f.clone())).records(), Err(Missing::NotKnown));
        let (other, _) = one(names("https://other.example.net"));
        Servers::new(Http::default(), &other, None, Some(f.clone())).records().unwrap();
        assert_eq!(start().records(), Ok(records.clone()));
        // The list's word wins at once: another address (whose port is not that one's), or none.
        say(&list, names("http://127.0.0.1:9"));
        let s = start();
        assert_eq!(s.records(), Ok("http://127.0.0.1:9".into()));
        assert!(s.meeting().unwrap_err().contains("cannot be found right now"), "no port of another server");
        say(&list, names(""));
        let (s, now) = (start(), Instant::now());
        assert_eq!(s.records_at(now), Ok("http://127.0.0.1:9".into()));
        say(&list, away());
        assert_eq!(start().records(), Ok("http://127.0.0.1:9".into()), "said once, it is still in the file");
        say(&list, names(""));
        assert_eq!(s.records_at(now + MOST), Err(Missing::NoneNamed));
        say(&list, away());
        assert_eq!(start().records(), Err(Missing::NotKnown), "nothing is left of it");
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn a_server_that_fails_makes_the_list_be_asked_soon() {
        let (old, _) = one(away());
        let (new, _) = one(meets(27022));
        let (beholder, list) = one(names(&old));
        let s = Servers::new(Http::default(), &beholder, None, None);
        let start = Instant::now();
        let at = |secs| s.records_at(start + Duration::from_secs(secs)).unwrap();
        assert_eq!(at(0), old);
        *list.lock().unwrap() = names(&new);
        assert_eq!(at(599), old, "it does its work");
        s.failed("https://another.example.net");
        assert_eq!(at(599), old, "not this one");
        assert!(s.meeting().is_err());
        assert_eq!(at(4), old, "with some time between");
        assert_eq!(at(62), new, "and not ten minutes");
        assert_eq!(s.meeting().as_deref(), Ok("127.0.0.1:27022"));
        let gaps: Vec<Duration> = (0..64).map(|_| some_time()).collect();
        assert!(gaps.iter().all(|g| (FIRST..=MOST).contains(g)) && gaps.iter().any(|g| *g != gaps[0]));
    }

    #[test]
    fn a_damaged_file_is_no_address() {
        let (beholder, list) = one(away());
        let f = file("damaged");
        let start = || Servers::new(Http::default(), &beholder, None, Some(f.clone()));
        let key = format!("{beholder}/v2/overbright/listings");
        let with = |k: Value| json!({ key.clone(): k }).to_string();
        for bad in [
            String::new(),
            "{\"http://".into(),
            "\0\0\0".into(),
            "[]".into(),
            with(json!(5)),
            with(json!({"records": "http://203.0.113.5:7300", "meeting": 5})),
            with(json!({"records": "https://a.example/x"})),
            with(json!({"records": "https://a.example", "meeting": 70000})),
        ] {
            std::fs::write(&f, &bad).unwrap();
            assert_eq!(start().records(), Err(Missing::NotKnown), "{bad}");
        }
        std::fs::write(&f, [0xff, 0xfe]).unwrap();
        assert_eq!(start().records(), Err(Missing::NotKnown));
        *list.lock().unwrap() = names("https://records.example.net");
        start().records().unwrap();
        *list.lock().unwrap() = away();
        assert_eq!(start().records(), Ok("https://records.example.net".into()), "and it is whole again");
        std::fs::remove_file(&f).unwrap();
    }

    #[test]
    fn a_typed_address_is_not_kept_and_changes_nothing_kept() {
        let (records, _) = one(meets(27021));
        let f = file("typed");
        let typed = || Servers::new(Http::default(), "http://127.0.0.1:9", Some(&records), Some(f.clone()));
        assert_eq!(typed().meeting().as_deref(), Ok("127.0.0.1:27021"));
        assert!(!f.exists());
        std::fs::write(&f, "as it was").unwrap();
        typed().meeting().unwrap();
        typed().failed(&records);
        assert_eq!(std::fs::read(&f).unwrap(), b"as it was");
        std::fs::remove_file(&f).unwrap();
    }

    /// What the game finds on Infinity itself. It reads the list and the records server's health, signs nobody in and sends
    /// nothing.
    #[test]
    #[ignore = "asks the live network, reading only"]
    fn what_the_network_says_now() {
        let s = Servers::new(Http::default(), crate::BEHOLDER, None, None);
        println!("records: {:?}", s.records());
        println!("meeting: {:?}", s.meeting());
        assert!(s.records().is_ok());
    }
}
