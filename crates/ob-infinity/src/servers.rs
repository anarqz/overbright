//! Where this game's servers are. None is built in: Beholder's list of the game names the records server (`records` in
//! its answer), and that server says at which UDP port of its machine lobbies are met (`meeting` in `/v1/health`).
use crate::GAME;
use crate::http::{Http, Method, QUICK, Reply, is_local};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an address is good before the list is asked again: the server may have moved.
const KNOWN_FOR: Duration = Duration::from_secs(600);
/// The first wait after no answer; it doubles up to [`MOST`], which is also the wait after "there is none".
const FIRST: Duration = Duration::from_secs(5);
const MOST: Duration = Duration::from_secs(60);

/// Why there is no address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Missing {
    /// The list could not be asked, or does not say.
    #[default]
    NotKnown,
    /// Beholder's own word: the game has none.
    NoneNamed,
}

#[derive(Default)]
struct Found {
    /// The last address the list named. It stays when the list is away or names none any more.
    at: Option<String>,
    missing: Missing,
    /// The list is asked again then.
    next: Option<Instant>,
    misses: u32,
}

pub(crate) struct Servers {
    http: Http,
    /// The address somebody typed, which the list does not change.
    given: Option<String>,
    list: String,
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

impl Servers {
    pub(crate) fn new(http: Http, beholder: &str, given: Option<&str>) -> Servers {
        let list = format!("{}/v2/{GAME}/listings", bare(beholder));
        Servers { http, given: given.map(bare), list, found: Mutex::default() }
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
        let mut f = self.found.lock().unwrap_or_else(|e| e.into_inner());
        if f.next.is_none_or(|t| t <= now) {
            f.next = Some(now + self.ask(&mut f));
        }
        f.at.clone().ok_or(f.missing)
    }

    /// How long the answer will do.
    fn ask(&self, f: &mut Found) -> Duration {
        let answer = self.http.send(Method::Get, &self.list, &[], None, QUICK);
        // Not everything that answers is Beholder, and an older one knows nothing of records servers.
        let says = |r: &Reply| r.ok() && r.body["records"].is_string() || r.status == 404 && r.code() == "UNKNOWN_GAME";
        let asked_to_wait = match answer {
            Ok(r) if says(&r) => {
                f.misses = 0;
                let named = r.body["records"].as_str().map(|a| bare(a).to_ascii_lowercase()).filter(|a| self.good(a));
                if let Some(a) = named {
                    if f.at.as_ref() != Some(&a) {
                        log::info!("infinity: the list names the records server {a}");
                    }
                    f.at = Some(a);
                    return KNOWN_FOR;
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
        let port = match self.http.send(Method::Get, &format!("{url}/v1/health"), &[], None, QUICK) {
            Ok(r) if r.ok() => r.body["meeting"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p != 0),
            Ok(r) => {
                log::warn!("infinity: the meeting server's port: {}", r.code());
                None
            }
            Err(e) => {
                log::warn!("infinity: the meeting server's port: {e}");
                None
            }
        };
        let port = port.ok_or_else(|| {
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
        let s = Servers::new(Http::default(), &format!("{url}/"), None);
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
        assert_eq!(at(now + 660, named("")), one);
        assert_eq!(at(now + 720, named("https://new.example.net")), Ok("https://new.example.net".into()));
    }

    #[test]
    fn plain_http_is_for_a_network_of_this_computer() {
        let s = |beholder: &str| Servers::new(Http::default(), beholder, None);
        assert!(s("http://127.0.0.1:7190").good("http://127.0.0.1:7300"));
        assert!(!s("http://127.0.0.1:7190").good("http://203.0.113.5:7300"));
        assert!(!s(crate::BEHOLDER).good("http://127.0.0.1:7300"));
    }

    #[test]
    fn a_typed_address_is_asked_of_nobody() {
        let s = Servers::new(Http::default(), "http://127.0.0.1:9", Some(" https://records.example.net/ "));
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
            Servers::new(Http::default(), &url, None).meeting()
        };
        let health = |v: Value| (200, v, "");
        assert_eq!(ask(json!("here"), health(json!({"ok": true, "meeting": 27021}))), Ok("127.0.0.1:27021".into()));
        // An ob-records from before it said so, one without a meeting server, one that is away.
        for h in [
            health(json!({"ok": true})),
            health(json!({"meeting": 0})),
            health(json!({"meeting": 70000})),
            (503, Value::Null, ""),
        ] {
            assert!(ask(json!("here"), h).unwrap_err().contains("cannot be found right now"));
        }
        let fine = || health(json!({"meeting": 27021}));
        assert!(ask(json!({"items": []}), fine()).unwrap_err().contains("Try again in a minute"));
        assert!(
            ask(json!({"items": [], "records": ""}), fine()).unwrap_err().contains("no meeting server for this game")
        );
    }
}
