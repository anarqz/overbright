//! Overbright on the Infinity network (docs/playing/infinity.md, docs/developing/infinity.md).
//!
//! The game is started by the Infinity Launcher, which signs the player in and keeps the account in one protected file
//! every Infinity game of this device reads. With that account this crate
//!
//! - signs in at the Identity Provider for friends, invitations and identity tokens ([`identity`]);
//! - lists this game's public lobbies and announces the one this game hosts ([`beholder`]);
//! - checks the identity token a joiner brings, so a name in a lobby is that player's own ([`token`]);
//! - tells the records server of the races and lobby visits ([`records`]).
//!
//! Where the game's own servers are is Beholder's list to say (`servers.rs`): no address of one is in the game.
//!
//! [`service::Service`] runs all of it on threads of its own: the game reads a [`service::Snapshot`] and sends commands,
//! and never waits on a socket.
//!
//! The account, the sign-in, the passes and their check are the Infinity SDK's (the crate `infinity`).
pub mod beholder;
pub mod http;
pub mod identity;
pub mod records;
mod servers;
pub mod service;
pub mod token;

/// This game's id on the network (Beholder's list, the friends' "playing", the invitations).
pub const GAME: &str = "overbright";

/// The game's App ID, which the network knows it by. It is no secret.
pub const APP: &str = "app_overbright_a44d2feab7cb9b4de883f954";

/// The network's own addresses, as the Infinity SDK has them.
pub use infinity::{BEHOLDER, IDENTITY, canonical};

/// Older releases whose lobbies this one can join: the same way to play and to talk to each other. To be emptied when a
/// release changes either.
const PLAYS_AS: [&str; 2] = ["0.17.0", "0.17.1"];

/// Whether this game, of version `ours`, can join a lobby of version `lobby`.
pub fn plays_with(lobby: &str, ours: &str) -> bool {
    lobby == ours || PLAYS_AS.contains(&lobby)
}

/// Text from the network as the menus may show it: no control characters, no edge spaces, at most `max` characters.
pub fn clean(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_string()
}

/// Puts `bytes` in the place of the file's, whole or not at all.
pub(crate) fn replace(file: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let part = file.with_extension("part");
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, file)
}

/// Seconds since 1970.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_official_addresses_are_one() {
        for a in ["https://id.anarqz.dev", "https://id.infinitymp.dev/", " HTTPS://ID.infinitymp.dev#identity "] {
            assert_eq!(canonical(a), canonical(IDENTITY));
        }
        assert_eq!(canonical("http://127.0.0.1:7999/"), "http://127.0.0.1:7999");
    }

    #[test]
    fn the_app_id_is_this_game_s_and_no_secret() {
        assert_eq!(infinity::app::AppKey::read(APP).unwrap().id(), GAME);
    }

    #[test]
    fn a_lobby_of_an_older_0_17_is_joined() {
        assert!(
            ["0.17.0", "0.17.1", "0.17.2"].iter().all(|v| plays_with(v, "0.17.2")) && plays_with("0.18.0", "0.18.0")
        );
        assert!(!plays_with("0.16.0", "0.17.2") && !plays_with("0.18.0", "0.17.2") && !plays_with("", "0.17.2"));
    }

    #[test]
    fn shown_text_is_cleaned() {
        assert_eq!(clean(" a\u{7}b\n ", 10), "ab");
        assert_eq!(clean("abcdef", 3), "abc");
    }
}
