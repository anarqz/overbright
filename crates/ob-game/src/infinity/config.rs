//! Where Infinity is set up: the environment the Infinity Launcher starts the game with.

/// Set by the Infinity Launcher for every game it starts.
const LAUNCHER: &str = "INFINITY_LAUNCHER";
/// `1`: on without the Launcher (development); `0`: off.
const SWITCH: &str = "OVERBRIGHT_INFINITY";
/// The network's addresses, when the Launcher is on another one than Infinity's.
const IDENTITY: &str = "INFINITY_IDENTITY";
const BEHOLDER: &str = "INFINITY_BEHOLDER";
const RECORDS: &str = "INFINITY_RECORDS";
/// This game's own names for two of them (development); the Launcher's win.
const OWN_BEHOLDER: &str = "OVERBRIGHT_BEHOLDER";
const OWN_RECORDS: &str = "OVERBRIGHT_RECORDS";
/// The room code of the public lobby to go to at the start (`join`).
const JOIN: &str = "OVERBRIGHT_INFINITY_JOIN";

/// The lobby the Launcher started the game for, if what it says is a room code at all.
pub(super) fn join() -> Option<String> {
    let said = std::env::var(JOIN).ok().filter(|v| !v.trim().is_empty())?;
    let code = room_code(&said);
    if code.is_none() {
        log::warn!("infinity: {JOIN} is not a room code: ignored");
    }
    code
}

/// A room code as the list gives it. Never a code with an address in it, which `JoinTarget` would take too.
fn room_code(said: &str) -> Option<String> {
    let code = said.trim();
    let room = ob_infinity::token::code_shaped(code)
        && matches!(ob_net::JoinTarget::parse(code), Ok(ob_net::JoinTarget::Room(_)));
    room.then(|| code.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub identity: String,
    pub beholder: String,
    /// The meeting server as `HOST:PORT` (`OVERBRIGHT_ONLINE_RENDEZVOUS`, `off` for none), else Infinity's. Without one
    /// lobbies cannot be made or joined.
    pub meeting: Option<String>,
    /// The meeting server's relay may be used (`OVERBRIGHT_ONLINE_RELAY`).
    pub relay: bool,
    /// The records server's address (`INFINITY_RECORDS`, else `OVERBRIGHT_RECORDS`; the second as `off`: none), else
    /// Infinity's. Without it nothing about the player's races leaves this computer.
    pub records: Option<String>,
    /// Where a hosted lobby's key and code are kept, and the records the server has not taken yet.
    pub home: std::path::PathBuf,
}

impl Config {
    /// `None`: Infinity is off.
    pub fn from_env() -> Option<Config> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Option<Config> {
        let get = |k: &str| get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let on = match get(SWITCH).as_deref() {
            Some("0" | "off") => false,
            Some(_) => true,
            None => get(LAUNCHER).as_deref() == Some("1"),
        };
        if !on {
            return None;
        }
        let identity = get(IDENTITY).unwrap_or_else(|| ob_infinity::IDENTITY.into());
        // Infinity's own servers go with Infinity's accounts: another network (a test's) names its own or has none.
        let ours = ob_infinity::canonical(&identity) == ob_infinity::canonical(ob_infinity::IDENTITY);
        let server = |var: &str, default: &str| match get(var) {
            Some(v) if v == "off" || v == "0" => None,
            Some(v) => Some(v),
            None => ours.then(|| default.to_string()),
        };
        Some(Config {
            beholder: get(BEHOLDER).or_else(|| get(OWN_BEHOLDER)).unwrap_or_else(|| ob_infinity::BEHOLDER.into()),
            meeting: server(ob_online::net::env::RENDEZVOUS, ob_infinity::MEETING),
            relay: !matches!(get(ob_online::net::env::RELAY).as_deref(), Some("off" | "0")),
            records: match get(OWN_RECORDS) {
                // Whoever wants nothing recorded: the Launcher's address does not change that.
                Some(v) if v == "off" || v == "0" => None,
                own => get(RECORDS).or(own).or_else(|| ours.then(|| ob_infinity::RECORDS.into())),
            },
            home: ob_core::platform::dirs::app().join("infinity"),
            identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Option<Config> {
        Config::from_vars(|k| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string()))
    }

    #[test]
    fn only_a_room_code_is_joined() {
        let code = ob_net::RoomCode::generate().to_text();
        assert_eq!(room_code(&format!(" {code} ")), Some(code.clone()));
        let mistyped = format!("{}{}", &code[..12], if code.ends_with('A') { 'B' } else { 'A' });
        for bad in ["", "R7KQ", "203.0.113.5:27020", &code.to_lowercase(), &format!("{code}-X"), &mistyped] {
            assert_eq!(room_code(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_launcher_or_the_switch_turns_it_on() {
        assert_eq!(with(&[]), None);
        assert_eq!(with(&[(IDENTITY, "https://id.example"), (LAUNCHER, "0")]), None);
        assert_eq!(with(&[(LAUNCHER, "1"), (SWITCH, "0")]), None);
        let c = with(&[(LAUNCHER, "1")]).unwrap();
        assert_eq!((c.identity.as_str(), c.beholder.as_str()), (ob_infinity::IDENTITY, ob_infinity::BEHOLDER));
        assert_eq!(
            (c.meeting.as_deref(), c.records.as_deref()),
            (Some(ob_infinity::MEETING), Some(ob_infinity::RECORDS))
        );
        assert!(c.relay);
        let c = with(&[
            (LAUNCHER, "1"),
            (OWN_RECORDS, "off"),
            (RECORDS, "https://records.example"),
            (ob_online::net::env::RENDEZVOUS, "off"),
        ])
        .unwrap();
        assert!(c.meeting.is_none() && c.records.is_none());
        // The Launcher's network is one: its addresses win over the game's own names for them.
        let own = [(OWN_BEHOLDER, "https://b.example"), (OWN_RECORDS, "https://r.example")];
        let c = with(&[&[(LAUNCHER, "1")][..], &own].concat()).unwrap();
        assert_eq!((c.beholder.as_str(), c.records.as_deref()), ("https://b.example", Some("https://r.example")));
        let theirs = [(BEHOLDER, "https://list.example"), (RECORDS, "https://records.example")];
        let c = with(&[&[(LAUNCHER, "1")][..], &own, &theirs].concat()).unwrap();
        assert_eq!(
            (c.beholder.as_str(), c.records.as_deref()),
            ("https://list.example", Some("https://records.example"))
        );
        let c = with(&[&[(LAUNCHER, "1"), (IDENTITY, "https://id.example")][..], &theirs].concat()).unwrap();
        assert_eq!(c.records.as_deref(), Some("https://records.example"), "another network with its own");
        let c = with(&[
            (SWITCH, "1"),
            (IDENTITY, "http://127.0.0.1:7999"),
            (ob_online::net::env::RENDEZVOUS, " meet.example:27021 "),
            (ob_online::net::env::RELAY, "off"),
        ])
        .unwrap();
        assert_eq!(c.identity, "http://127.0.0.1:7999");
        assert_eq!((c.meeting.as_deref(), c.relay), (Some("meet.example:27021"), false));
        assert_eq!(c.records, None, "another network's players are not sent to Infinity's records");
    }
}
