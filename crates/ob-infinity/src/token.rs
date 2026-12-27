//! Identity tokens (`nplnid1.<payload>.<signature>`): the Identity Provider's signed word that a player signed in,
//! addressed to one place. A lobby's host checks the token each joiner brings with the Identity Provider's public keys,
//! so a name in the lobby is that player's gamertag and nobody else's.
//!
//! The address a token is for is the lobby's room part as a host name under `.invalid` (a name that never resolves):
//! the host of one lobby cannot use a joiner's token in another.
use infinity::token::Bad;
use serde_json::Value;
use std::sync::{Arc, Mutex, MutexGuard};

const SUFFIX: &str = ".overbright.invalid";

/// The address of the lobby with this room part (the first block of its code): what its players' tokens are for.
pub fn audience(room_part: &str) -> String {
    format!("https://{}{SUFFIX}", room_part.to_ascii_lowercase())
}

/// A lobby's address with its whole code, for the host's friends to join by.
pub fn server_of(code: &str) -> String {
    audience(code)
}

/// `text` for the log: what is before the lobbies' common ending, a code or a part of one, is not told.
pub fn without_rooms(text: &str) -> String {
    let mut parts: Vec<&str> = text.split(SUFFIX).collect();
    let end = parts.pop().unwrap_or_default();
    let hidden = parts.iter().map(|p| {
        let room = p.bytes().rev().take_while(|c| c.is_ascii_alphanumeric() || b"-_.".contains(c)).count();
        format!("{}***{SUFFIX}", &p[..p.len() - room])
    });
    hidden.collect::<String>() + end
}

/// The room code in an address [`server_of`] made; `None` for any other (a room part alone, another game's server).
pub fn code_of(server: &str) -> Option<String> {
    let code = server.strip_prefix("https://")?.strip_suffix(SUFFIX)?.to_ascii_uppercase();
    code_shaped(&code).then_some(code)
}

/// Whether `code` has a room code's shape (`XXXX-XXXX-XXX`); whether it is one, its reader checks.
pub fn code_shaped(code: &str) -> bool {
    let b: Vec<usize> = code.split('-').map(str::len).collect();
    b == [4, 4, 3] && code.bytes().all(|c| c == b'-' || c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// The Identity Provider's public keys and the Infinity SDK's check with them, shared by the service that fetches them and
/// the host that checks.
#[derive(Clone)]
pub struct Keyring(Arc<Mutex<infinity::token::Keyring>>);

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keyring(..)")
    }
}

impl Keyring {
    /// For passes of the Identity Provider at `identity`; no keys yet.
    pub fn new(identity: &str) -> Keyring {
        Keyring(Arc::new(Mutex::new(infinity::token::Keyring::new(identity))))
    }

    fn lock(&self) -> MutexGuard<'_, infinity::token::Keyring> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// Whether an unknown key was named since the last call.
    pub fn take_missed(&self) -> bool {
        std::mem::take(&mut self.lock().missed)
    }

    /// Takes the answer of `GET /identity/v1/keys`. `Err`: no usable key in it (the old ones stay).
    pub fn fill(&self, answer: &Value) -> Result<(), String> {
        if self.lock().fill(answer) { Ok(()) } else { Err("the Identity Provider named no key".into()) }
    }

    /// The gamertag `token` was signed for, when it is for `audience`, for this game or for none named, and good at `now`
    /// (Unix seconds). `Err`: why not, in words for the joiner. Never waits on the network.
    pub fn check(&self, token: &str, audience: &str, now: u64) -> Result<String, &'static str> {
        self.lock().check(token, audience, crate::GAME, now).map(|p| p.name).map_err(|bad| match bad {
            Bad::Invalid => "that Infinity sign-in is not valid",
            Bad::UnknownKey => "the host cannot check Infinity sign-ins right now: try again in a moment",
            Bad::OtherPlace => "that Infinity sign-in is for another lobby or another game",
            Bad::Expired => "that Infinity sign-in has run out: join again (and check both computers' clocks)",
        })
    }
}

/// Tests (this crate's and, through the feature-free path, the game's): an Identity Provider's signer.
#[doc(hidden)]
pub mod test_issuer {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    const PREFIX: &str = "nplnid1";

    pub struct Issuer {
        pub iss: String,
        key: Ed25519KeyPair,
    }

    impl Issuer {
        pub fn new(iss: &str, seed: u8) -> Issuer {
            Issuer { iss: iss.into(), key: Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("a 32-byte seed") }
        }
        pub fn keys(&self) -> Value {
            serde_json::json!({"issuer": self.iss, "keys": [{"kid": "id1", "publicKey": B64.encode(self.key.public_key().as_ref())}]})
        }
        /// A pass that names no game, as the games from before the network's apps ask for.
        pub fn sign(&self, name: &str, aud: &str, now: u64) -> String {
            self.sign_for(name, aud, None, now)
        }
        /// With a `game`: good in that one alone.
        pub fn sign_for(&self, name: &str, aud: &str, game: Option<&str>, now: u64) -> String {
            let mut claims = serde_json::json!({"v": 1, "iss": self.iss, "kid": "id1", "sub": name.to_lowercase(),
                "uid": format!("u-{}", name.to_lowercase()), "name": name, "aud": aud, "iat": now, "exp": now + 600});
            if let Some(game) = game {
                claims["game"] = game.into();
            }
            let input = format!("{PREFIX}.{}", B64.encode(claims.to_string()));
            let sig = self.key.sign(input.as_bytes());
            format!("{input}.{}", B64.encode(sig.as_ref()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{test_issuer::Issuer, *};
    use crate::IDENTITY;

    /// Its first name: passes may still name it.
    const FIRST: &str = "https://id.anarqz.dev";

    #[test]
    fn a_token_is_good_for_its_lobby_while_fresh() {
        let i = Issuer::new(IDENTITY, 1);
        let ring = Keyring::new(IDENTITY);
        let aud = audience("R7KQ");
        assert_eq!(aud, "https://r7kq.overbright.invalid");
        let t = i.sign("Ann", &aud, 1000);
        assert!(ring.check(&t, &aud, 1000).is_err() && ring.take_missed() && !ring.take_missed(), "no keys yet");
        ring.fill(&i.keys()).unwrap();
        assert_eq!(ring.check(&t, &aud, 1000).as_deref(), Ok("Ann"));
        assert_eq!(ring.check(&t, &aud, 1660).as_deref(), Ok("Ann"));
        assert!(ring.check(&t, &aud, 1661).is_err() && ring.check(&t, &aud, 939).is_err());
        assert!(ring.check(&t, &audience("AAAA"), 1000).is_err(), "another lobby");
        // The official Identity Provider's two names are one; any other is not.
        assert_eq!(ring.check(&Issuer::new(FIRST, 1).sign("Ann", &aud, 1000), &aud, 1000).as_deref(), Ok("Ann"));
        assert!(ring.check(&Issuer::new("https://evil.example", 1).sign("Ann", &aud, 1000), &aud, 1000).is_err());
        assert!(ring.check(&Issuer::new(IDENTITY, 2).sign("Ann", &aud, 1000), &aud, 1000).is_err(), "another key");
        // A pass may name the game it is for: this one, or it is no good here.
        assert_eq!(ring.check(&i.sign_for("Ann", &aud, Some(crate::GAME), 1000), &aud, 1000).as_deref(), Ok("Ann"));
        assert!(ring.check(&i.sign_for("Ann", &aud, Some("mkwmp"), 1000), &aud, 1000).is_err(), "another game");
        // Any changed byte ends it.
        let mut bytes = t.clone().into_bytes();
        bytes[20] ^= 1;
        assert!(ring.check(&String::from_utf8(bytes).unwrap(), &aud, 1000).is_err());
        for bad in ["", "nplnid1", "nplnid1..", "nplnid1.e30.x", "x.y.z.w"] {
            assert!(ring.check(bad, &aud, 1000).is_err(), "{bad}");
        }
        assert!(ring.fill(&serde_json::json!({})).is_err() && !ring.is_empty(), "the old keys stay");
    }

    #[test]
    fn the_log_names_no_lobby() {
        let of = |a: String| format!("Infinity makes out no pass for overbright to {a}: SERVER_NOT_REGISTERED");
        let hidden = of("https://***.overbright.invalid".into());
        assert_eq!(without_rooms(&of(audience("R7KQ"))), hidden);
        assert_eq!(without_rooms(&of(server_of("R7KQ-2XMB-T4A"))), hidden);
        let two = format!("{}, {}", audience("R7KQ"), audience("AAAA"));
        assert_eq!(without_rooms(&two), "https://***.overbright.invalid, https://***.overbright.invalid");
        for as_it_is in ["", "signed in to Infinity as Ann", "https://overbright.infinitymp.dev does not answer: x"] {
            assert_eq!(without_rooms(as_it_is), as_it_is);
        }
    }

    #[test]
    fn a_lobby_s_address_carries_its_code() {
        let code = "R7KQ-2XMB-T4A";
        assert_eq!(code_of(&server_of(code)).as_deref(), Some(code));
        for no in [
            audience("R7KQ"),
            "https://play.example.net".into(),
            "https://a-b.overbright.invalid".into(),
            String::new(),
        ] {
            assert_eq!(code_of(&no), None, "{no}");
        }
        assert!(!code_shaped("r7kq-2xmb-t4a") && !code_shaped("R7KQ2XMBT4A"));
    }
}
