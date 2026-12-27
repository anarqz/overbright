//! The server over real HTTP, with a made-up Identity Provider that only names its keys.
use ob_infinity::http::{Http, Method, QUICK};
use ob_infinity::records::{Ended, test_race};
use ob_infinity::token::test_issuer::Issuer;
use ob_records::{App, Network, Options, store::Store};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A folder of one test's own, gone with it.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("ob-records-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn network(&self, identity: &str) -> Network {
        Network { identity: identity.into(), key_file: self.0.join("infinity.key"), secret: String::new() }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A made-up Identity Provider that only names its keys.
fn identity() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let identity = format!("http://{}", l.local_addr().unwrap());
    let keys = Issuer::new(&identity, 4).keys().to_string();
    std::thread::spawn(move || {
        for mut c in l.incoming().flatten() {
            let _ = c.read(&mut [0; 4096]);
            let _ = write!(c, "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{keys}", keys.len());
        }
    });
    identity
}

#[test]
fn games_tell_and_read() {
    let (identity, folder) = (identity(), Folder::new("tell"));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let app = App::new(Store::memory().unwrap(), &format!("{url}/"), folder.network(&identity)).unwrap();
    std::thread::spawn(move || ob_records::serve(app, l, std::future::pending()));

    let http = Http::default();
    let post = |who: &str, aud: &str, body: &str| {
        let t = Issuer::new(&identity, 4).sign(who, aud, ob_infinity::unix_now());
        http.send(
            Method::Post,
            &format!("{url}/v1/events"),
            &[("Authorization", &format!("Bearer {t}"))],
            Some(body.as_bytes()),
            QUICK,
        )
        .unwrap()
    };
    let get = |path: &str| http.send(Method::Get, &format!("{url}{path}"), &[], None, QUICK).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while post("Ann", &url, "{}").code() == "TOKEN_INVALID" {
        assert!(Instant::now() < end, "the keys");
        std::thread::sleep(Duration::from_millis(50));
    }
    let order = [("Ann", Ended::Finished), ("Bob", Ended::Finished)];
    let batch =
        |who: &str| json!({"version": "0.12.0", "events": [test_race(Some("r7kq-5"), who, &order)]}).to_string();
    assert_eq!(post("Ann", "https://elsewhere.example", &batch("Ann")).status, 401, "a token for another place");
    assert_eq!(
        http.send(Method::Post, &format!("{url}/v1/events"), &[], Some(b"{}"), QUICK).unwrap().code(),
        "TOKEN_REQUIRED"
    );
    for who in ["Ann", "Bob"] {
        let r = post(who, &url, &batch(who));
        assert_eq!((r.status, &r.body["taken"]), (200, &json!(1)), "{:?}", r.body);
    }
    assert_eq!(post("Cid", &url, &batch("Ann")).body["taken"], 0, "somebody else's race");
    let big = json!({"version": "1", "events": vec![Value::Null; 33]}).to_string();
    assert_eq!(post("Ann", &url, &big).status, 413);
    assert_eq!(get("/v1/players/ann").body["online"][0]["wins"], 1);
    assert_eq!(get("/v1/players/Nobody").status, 404);
    assert_eq!(get("/v1/boards/month").body["lines"][0]["name"], "Ann");
    assert_eq!(get("/v1/boards/circuit/4001").body["lines"][0]["value"], 29_000);
    assert_eq!(get("/v1/boards/circuit/4001?by=race&laps=2").body["lines"].as_array().unwrap().len(), 2);
    assert_eq!((get("/v1/boards/tea/1").status, get("/v1/boards/drift/1?by=x").status), (404, 400));
    // One player cannot keep the server busy.
    assert!((0..40).any(|_| post("Ann", &url, "{}").status == 429));
    assert_eq!(post("Bob", &url, "{}").status, 400);
}

/// The passes of the released games name no game. One that names this game is as good, one for another game is not. The
/// network's keys are kept, so that a server that starts while the network is away knows its players.
#[test]
fn a_pass_is_for_this_game_and_the_keys_are_kept() {
    let (identity, folder) = (identity(), Folder::new("game"));
    let http = Http::default();
    // It never stops in a test, and holds its key as long: the second one starts from a copy of what is kept.
    let start = |network: Network| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let app = App::new(Store::memory().unwrap(), "https://records.example.net", network).unwrap();
        let url = format!("http://{}/v1/events", l.local_addr().unwrap());
        std::thread::spawn(move || ob_records::serve(app, l, std::future::pending()));
        url
    };
    let says = |url: &str, game: Option<&str>| {
        let aud = "https://records.example.net";
        let t = Issuer::new(&identity, 4).sign_for("Ann", aud, game, ob_infinity::unix_now());
        let body = json!({"version": "0.17.0", "events": []}).to_string();
        let auth = format!("Bearer {t}");
        http.send(Method::Post, url, &[("Authorization", &auth)], Some(body.as_bytes()), QUICK).unwrap().status
    };
    let url = start(folder.network(&identity));
    let end = Instant::now() + Duration::from_secs(10);
    while says(&url, None) != 200 {
        assert!(Instant::now() < end, "the keys");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!([None, Some("overbright"), Some("mkwmp")].map(|g| says(&url, g)), [200, 200, 401]);

    let kept = folder.0.join("infinity.key.network");
    let end = Instant::now() + Duration::from_secs(5);
    while !kept.is_file() {
        assert!(Instant::now() < end, "the keys are kept");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The same Identity Provider by name, but this one hears nothing from it.
    let mut old: Value = serde_json::from_slice(&std::fs::read(&kept).unwrap()).unwrap();
    old["identity"] = json!("http://127.0.0.1:9");
    let away = Folder::new("away");
    std::fs::write(away.0.join("infinity.key.network"), old.to_string()).unwrap();
    let url = start(away.network("http://127.0.0.1:9"));
    let mut t = Issuer::new(&identity, 4);
    t.iss = "http://127.0.0.1:9".into();
    let auth = format!("Bearer {}", t.sign("Ann", "https://records.example.net", ob_infinity::unix_now()));
    let r = http.send(Method::Post, &url, &[("Authorization", &auth)], Some(b"{\"version\":\"1\",\"events\":[]}"), QUICK);
    assert_eq!(r.unwrap().status, 200, "at once, with nobody to ask");
}

/// A server with the app's secret runs; with another app's, or with none that can be read, it says why and does not.
#[test]
fn the_app_s_secret_is_of_this_app() {
    let folder = Folder::new("secret");
    let open = |secret: &str, file: &str| {
        let network = Network { secret: secret.into(), key_file: folder.0.join(file), ..folder.network("http://127.0.0.1:9") };
        App::new(Store::memory().unwrap(), "https://records.example.net", network).map(|_| ())
    };
    let made_up = "A".repeat(43);
    assert_eq!(open(&format!("secret_overbright_{made_up}\n"), "a"), Ok(()));
    for bad in [format!("secret_mkwmp_{made_up}"), format!("app_overbright_{made_up}"), "x".into()] {
        let why = open(&bad, "b").unwrap_err();
        assert!(!why.contains(&made_up), "{why}");
    }
}

/// A server that players reach under two addresses: whichever a pass is made out to, it is the same player, with one
/// record and one budget. One for a third address is refused, and without the second address so is the second's.
#[test]
fn passes_for_either_address_are_the_same_player_s() {
    use ob_records::flood::{Flood, Mode};
    const NEW: &str = "https://records.example.org";
    const OLD: &str = "https://records.example.net";
    let (identity, folder) = (identity(), Folder::new("also"));
    let http = Http::default();
    let start = |key: &str, also: &[&str], meeting: Option<u16>| {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let network = Network { key_file: folder.0.join(key), ..folder.network(&identity) };
        let also = also.iter().map(|a| a.to_string()).collect();
        let options = Options { also, flood: Flood::new(Mode::Enforce), meeting };
        let app = App::with(Store::memory().unwrap(), NEW, network, options).unwrap();
        std::thread::spawn(move || ob_records::serve(app, l, std::future::pending()));
        url
    };
    let ask = |method, url: String, who: &str, aud: &str, from: &str, body: Option<&str>| {
        let auth = format!("Bearer {}", Issuer::new(&identity, 4).sign(who, aud, ob_infinity::unix_now()));
        let head = [("Authorization", auth.as_str()), ("X-Forwarded-For", from)];
        http.send(method, &url, &head, body.map(str::as_bytes), QUICK).unwrap()
    };
    let post = |url: &str, who: &str, aud: &str, body: &Value| {
        ask(Method::Post, format!("{url}/v1/events"), who, aud, "198.51.100.1", Some(&body.to_string()))
    };
    let none = json!({"version": "0.17.1", "events": []});
    let ready = |url: &str, aud: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while post(url, "Eve", aud, &none).status != 200 {
            assert!(Instant::now() < end, "the keys for {aud}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let health = |url: &str| http.send(Method::Get, &format!("{url}/v1/health"), &[], None, QUICK).unwrap().body;

    // Its own address again, also with a slash, is not another one.
    let url = start("two", &[OLD, NEW, &format!("{NEW}/"), OLD], Some(27021));
    ready(&url, NEW);
    ready(&url, OLD);
    assert!(folder.0.join("two.also1").is_file() && !folder.0.join("two.also2").exists());
    assert_eq!(post(&url, "Ann", "https://elsewhere.example", &none).status, 401);
    assert_eq!((&health(&url)["ok"], &health(&url)["meeting"]), (&json!(true), &json!(27021)));

    // One race told under both is counted once, and a second one adds to the same record.
    let race = |key: &str| {
        let order = [("Ann", Ended::Finished), ("Bob", Ended::Finished)];
        json!({"version": "0.17.1", "events": [test_race(Some(key), "Ann", &order)]})
    };
    let (first, again) = (race("r7kq-5"), race("r7kq-5"));
    assert_eq!(post(&url, "Ann", OLD, &first).body["refused"], json!([]));
    assert_eq!(post(&url, "Ann", NEW, &first).body["refused"], json!([]), "the same event again");
    assert_eq!(post(&url, "Ann", NEW, &again).body["refused"][0]["why"], "another race", "told once for each player");
    assert_eq!(post(&url, "ann", NEW, &race("r7kq-6")).body["refused"][0]["why"], Value::Null);
    let ann = http.send(Method::Get, &format!("{url}/v1/players/Ann"), &[], None, QUICK).unwrap().body;
    assert_eq!(ann["races"], 2, "{ann}");

    // The budgets are the player's, not the address's: events, and any request.
    assert!((0..40).any(|_| post(&url, "Cid", OLD, &none).status == 429));
    assert_eq!(post(&url, "Cid", NEW, &none).status, 429);
    let month = |who: &str, aud: &str, from: &str| {
        ask(Method::Get, format!("{url}/v1/boards/month"), who, aud, from, None).status
    };
    assert!((0..2000).any(|_| month("Dan", OLD, "198.51.100.2") == 429));
    let refused = (0..20).filter(|_| month("Dan", NEW, "198.51.100.3") == 429).count();
    assert!(refused >= 10, "{refused} of 20: the budget grows a little meanwhile");
    assert_eq!(month("Bob", NEW, "198.51.100.3"), 200);

    // As before without it.
    let url = start("one", &[], None);
    ready(&url, NEW);
    assert_eq!(post(&url, "Ann", OLD, &none).status, 401);
    assert_eq!(health(&url), json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}));
    assert!(!folder.0.join("one.also1").exists());

    // Checked as the first one is.
    let options = Options { also: vec!["records.example.net".into()], ..Options::default() };
    let network = Network { key_file: folder.0.join("bad"), ..folder.network(&identity) };
    let why = App::with(Store::memory().unwrap(), NEW, network, options).err().unwrap();
    assert!(why.contains("records.example.net") && why.contains("is not a server's address"), "{why}");
}

/// What is kept for a second address is made anew at each start: nothing in it can keep the server from starting. What is
/// the first one's stays as it is.
#[test]
fn a_damaged_file_of_a_second_address_stops_nothing() {
    const NEW: &str = "https://records.example.org";
    const OLD: &str = "https://records.example.net";
    // An Identity Provider that is away: the keys are those that the first address has kept.
    const AWAY: &str = "http://127.0.0.1:9";
    let folder = Folder::new("damaged");
    let file = |name: &str| folder.0.join(name);
    let issuer = || Issuer::new(AWAY, 4);
    let mut kept = issuer().keys();
    kept["identity"] = json!(AWAY);
    let kept = kept.to_string();
    std::fs::write(file("infinity.key.network"), &kept).unwrap();
    // A start, what passes for the first address, the second and a third are answered, and the end.
    let run = || {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/events", l.local_addr().unwrap());
        let options = Options { also: vec![OLD.into()], ..Options::default() };
        let app = App::with(Store::memory().unwrap(), NEW, folder.network(AWAY), options).unwrap();
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let ended = async move {
            while stopped.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let served = std::thread::spawn(move || ob_records::serve(app, l, ended));
        let http = Http::default();
        let says = [NEW, OLD, "https://elsewhere.example"].map(|aud| {
            let auth = format!("Bearer {}", issuer().sign("Ann", aud, ob_infinity::unix_now()));
            let body = b"{\"version\":\"1\",\"events\":[]}";
            http.send(Method::Post, &url, &[("Authorization", &auth)], Some(body), QUICK).unwrap().status
        });
        drop((http, stop));
        served.join().unwrap().unwrap();
        says
    };
    assert_eq!(run(), [200, 200, 401]);
    let first = std::fs::read(file("infinity.key")).unwrap();
    let second = std::fs::read(file("infinity.key.also1")).unwrap();
    for damaged in [&b"this is no key"[..], &second[..20], &[0; 45], b""] {
        std::fs::write(file("infinity.key.also1"), damaged).unwrap();
        std::fs::write(file("infinity.key.also1.network"), &kept[..kept.len() / 2]).unwrap();
        assert_eq!(run(), [200, 200, 401], "{damaged:?}");
        let anew = std::fs::read(file("infinity.key.also1")).unwrap();
        assert!(anew.len() == second.len() && anew != damaged);
        assert_eq!(std::fs::read_to_string(file("infinity.key.also1.network")).unwrap(), kept);
    }
    // One that cannot be made: the first address goes on alone.
    std::fs::remove_file(file("infinity.key.also1")).unwrap();
    std::fs::create_dir(file("infinity.key.also1")).unwrap();
    assert_eq!(run(), [200, 401, 401]);
    assert_eq!(std::fs::read(file("infinity.key")).unwrap(), first, "the server's own key is never touched");
    assert_eq!(std::fs::read_to_string(file("infinity.key.network")).unwrap(), kept);
    // But one that is damaged of the server's own is not written over.
    std::fs::write(file("infinity.key"), "this is no key").unwrap();
    assert!(App::new(Store::memory().unwrap(), NEW, folder.network(AWAY)).is_err());
    assert_eq!(std::fs::read(file("infinity.key")).unwrap(), b"this is no key");
}

#[test]
fn every_request_counts_against_the_address_its_proxy_names() {
    use ob_records::flood::{Flood, Mode};
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let folder = Folder::new("flood");
    let network = folder.network("http://127.0.0.1:9");
    let options = Options { flood: Flood::new(Mode::Enforce), ..Options::default() };
    let app = App::with(Store::memory().unwrap(), &url, network, options).unwrap();
    std::thread::spawn(move || ob_records::serve(app, l, std::future::pending()));
    let http = Http::default();
    let get = |from: &str| {
        let h = [("X-Forwarded-For", from)];
        http.send(Method::Get, &format!("{url}/v1/boards/month"), &h, None, QUICK).unwrap()
    };
    // 300 at once, then over the budget: refused (enforce), and only for that address.
    let began = Instant::now();
    let first_refused = (0..2000).position(|_| get("10.0.0.1, 198.51.100.9").status == 429).expect("refused");
    // The budget grows by 10 a second meanwhile, which counts on a busy computer.
    let most = 305 + began.elapsed().as_millis() as usize / 100;
    assert!((295..=most).contains(&first_refused), "{first_refused} of {most}");
    assert_eq!(get("198.51.100.9").code(), "RATE_LIMITED");
    assert_eq!(get("198.51.100.10").status, 200, "another address is another player");
    assert_eq!(get("10.0.0.1, 198.51.100.10").status, 200, "the proxy's own (last) entry is the one that counts");
}
