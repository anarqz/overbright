# Infinity in this fork

What players see is in [Playing on Infinity](../playing/infinity.md). This page is for whoever works on it, merges
upstream's changes into it, or runs its server.

## Where it is

| Part | What it holds |
|---|---|
| `crates/ob-infinity` | The services' client, without the game: Beholder's list, friends and invitations, the queue of records, where the servers are (`servers.rs`). The Launcher's account, the sign-in, the passes and their check are the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk)'s (the crate `infinity`, at the commit `Cargo.toml` names). `service.rs` runs it on its own threads; the game reads a `Snapshot`. |
| `crates/ob-game/src/infinity/` | The game's side: `config.rs` (environment), `start.rs` (making and joining lobbies, who is let in), `flow.rs` (menus), `room.rs` (the lobby's Game Room: upstream's `menus::lan_room`, led back to our menu), `join.rs` (a lobby chosen in the Launcher), `records.rs` (what is told of a race). |
| `crates/ob-menus/.../screens/server_list.rs` | The list, in the original's LAN screen. |
| `crates/ob-records` | The server: records, and optionally the meeting server and relay. |
| `ob-server`, `Gate` | The host's question "may this player in?", asked with the hello's build string. |

The rest of the game is touched by one-line hooks that do nothing when Infinity is off. Keep it so: upstream's
changes are merged into this fork, and each hook is a place where that can conflict. Find them with
`git grep -n infinity -- src crates ':!crates/ob-game/src/infinity' ':!crates/ob-infinity' ':!crates/ob-records'`.

The protocol's version is upstream's. The hello's build string may be longer than upstream allows
(`limits::BUILD_CHARS`), since it carries the player's token behind the version.

## Settings

| Variable | Meaning |
|---|---|
| `INFINITY_LAUNCHER=1` | Set by the Launcher: Infinity is on. |
| `OVERBRIGHT_INFINITY` | `1` turns it on without the Launcher (development), `0` off. |
| `INFINITY_IDENTITY` | The Identity Provider, if not Infinity's. |
| `INFINITY_BEHOLDER` | Beholder, if not Infinity's. Without it, `OVERBRIGHT_BEHOLDER`. |
| `OVERBRIGHT_ONLINE_RENDEZVOUS` | The meeting server, `HOST:PORT`, instead of the one the records server names. `off`: none, so lobbies cannot be made or joined. |
| `OVERBRIGHT_ONLINE_RELAY` | `off`: never use the meeting server's relay. |
| `INFINITY_RECORDS` | The records server's URL, instead of the one in Beholder's list, for trying one. Without it, `OVERBRIGHT_RECORDS`. |
| `OVERBRIGHT_RECORDS=off` | Nothing is recorded, whatever the Launcher and the list say, so nothing about races leaves the computer. |
| `OVERBRIGHT_INFINITY_JOIN` | The room code of a public lobby (`meta.code` of its listing) to go to once the main menu is up. The game looks it up in the public list first, and says so if it is gone, full or of another version. |

With another Identity Provider and Infinity's Beholder nothing is recorded and no lobby can be made unless a server is named here:
the servers in Infinity's list go with Infinity's accounts.

The Launcher sets the game up with `game --set-root <folder>`, its data folder in `NFSU2_DATA_DIR`. With
`RECOMPLAUNCHER` set that command also says `progress 1 ...`, or `wrong-input game <reason>` for a folder that is not the
game's. `overbright` started from the Launcher gets the same data folder as `RECOMPLAUNCHER_DATA`, and with
`INFINITY_LAUNCHER=1` it does not look for new versions: it knows upstream's releases only, and the Launcher updates the
game.

## Where the servers are

No address of a game server is in the code, the settings or a release, so that a server can move without a new one:

1. Beholder's list of the game (`GET /v2/overbright/listings`) names the records server in `records`. It is set on the page of
   the game's app on the network's site.
2. That server's `GET /v1/health` tells the UDP port of the meeting server in `meeting`: it runs on the same machine, under the
   same name.

| `records` in the list | What the game does |
|---|---|
| An address (`https://host[:port]`) | It is used. The list is asked again after 10 minutes, and the address stays until the list names another. |
| `""` | The game has no records server. One known before is forgotten when the list says so twice in a row, a minute or more apart: once may be a mistake, and would close every lobby. Races wait in the file all the same, and the list is asked again after a minute. |
| No such key, or no answer | The address and the port known last are used. Without any, races wait in the file. The list is asked again after 5 seconds, then less often, up to a minute. |

What was known last is in `infinity/servers.json` in the data folder, by the list that said it. It is read by the same rules as
the list (`https` only), never before the list was asked, and a typed address is never written there. When the records server
fails (no answer, a refused pass, an answer that is no records server's) the list is asked again within 5 to 60 seconds,
by chance, and not after the 10 minutes: it may have moved.

What an old address may cost, only while the list is silent: whoever has that name and a certificate for it is told the
player's gamertag and the races that wait, with a pass that is good for that address alone, and for minutes. (A new server
that still takes passes for the old name takes that one too, so do not let go of a name while a server has it in
`--also-url`.) A race leaves the file only when a records server says it took it, so the old server, if it still runs, may
take some that the new one never sees. And players sent to two meeting servers do not find each other. When a server moves,
let the old name lead to the new one for a while (`--also-url`), and keep the name.

The list is asked only when an address is needed. While there is none, *Your record* says so, and so does whoever tries to
make or join a lobby. The file of waiting races (`infinity/records.json` in the data folder) names no server: what an older
release left in it goes to the server in the list.

`scripts/release/addresses.py` refuses a release that has a game server's address in any of its files. There is one exception for
now, `rooms.records` in `infinity.json`: the Launchers up to 0.2.1 know the records server from there only. The known game
servers' names are listed in it and refused wherever they stand; add a new game's there.

## How a lobby works

1. The host's game starts its own server inside the game, registers a room with the meeting server and gets a room code.
   It sets up the room's game (upstream's `StageSetup`), as does a game that takes the lobby over: a room without one has
   no Ready or Start. Access *Open* is our public list.
2. It announces the lobby on Beholder under the game `overbright`, with the code in `meta.code` and whether a race is
   on in `meta.racing`. A friends lobby is not announced.
3. A player who joins asks the Identity Provider for a token addressed to `https://<room part>.overbright.invalid` and
   sends it with the hello. A token for one lobby is worth nothing in another. It names the game, with the App ID
   (`ob_infinity::APP`, which is no secret), so that it is worth nothing in another game either. When the Identity Provider
   answers `SERVER_NOT_REGISTERED`, because it does not know those addresses as this game's, the token is asked for
   without the game, as every release up to 0.17.0 does.
4. The host's `Gate` checks the signature, the address, the game if one is named, the expiry and that the name in the token
   is the name in the hello.

Who is signed in can change in the Launcher while the game runs. In a lobby, or on the way into one, another
account ends the stay, with the reason, also when it cannot sign in; signing out only says so. What is recorded goes under the
name of who began the race or was in the lobby, and is sent when they are the one signed in.

A code leads whoever holds it to the room, and the list is public. What keeps a stranger from using somebody's name is
step 4, not the code.

## The server

One program and one SQLite file:

```
cargo build --release -p ob-records
ob-records --db records.db --url https://records.example --meeting 0.0.0.0:27021 --meeting-identity meeting.id --relay
```

It listens for HTTP on `127.0.0.1:7300`, behind a TLS proxy of yours. `--url` must be the address Beholder's list gives the
games, in lower case and without a slash at the end, because players' passes are addressed to that very text. The meeting
server's UDP port must be open to the internet, and the name in `--url` must lead to this machine for UDP too: the games
look for the meeting server there. With `--relay` the traffic of players who cannot reach each other passes through this
machine.

A server that moves to another address keeps the players of the old one with `--also-url URL` (several times, or
`OVERBRIGHT_ALSO_URL` with commas; the flag wins): passes addressed to it are taken too. Whichever a pass is for, it is the
same player, with one record and one budget. The network must also give passes for both, and the proxy must answer for both.

| Request | Answer |
|---|---|
| `POST /v1/events` | Takes a player's events, with their token. An event's id is taken once, so a game may send again. |
| `GET /v1/players/{name}` | Their record. |
| `GET /v1/boards/month[?last=1]` | The month's points. |
| `GET /v1/boards/{mode}/{track}?by=lap\|race\|score&laps=N&reverse=1` | The best on a track. |
| `GET /v1/health` | Whether it runs, its version, and in `meeting` the UDP port of its meeting server, if that runs. |

Who a player is comes from the [Infinity SDK](https://github.com/InfinityMP/infinity-sdk) (`infinity::server`). A pass is
checked here, with the network's public keys and nobody asked: its signature, its time, that it is addressed to `--url`
or an `--also-url`, and its `game`. One that names no game is good, because the games up to 0.17.0 ask for such passes; one for another game is
refused. The meeting server and the relay know no accounts: the host of a lobby checks its players itself.

Two files are made beside the database: `infinity.key` (`--key-file`), the server's own key, which only one server at a time
can use, and `infinity.key.network`, the network's public keys. With the second, a server that starts while the
network is away knows its players at once. Each `--also-url` has two such files of its own (`infinity.key.also1`, …), made
anew at every start. If they cannot be made, the log says so and the server runs without that address.

**The app's secret is not needed.** The server is in no list and reports no results to another, which is all that a secret
is for; players' passes are made out to it because its address is the app's records server on the network's site. If it is
ever to run as the app's own, `--secret-file FILE`, `OVERBRIGHT_APP_SECRET_FILE=FILE` or `OVERBRIGHT_APP_SECRET=SECRET` gives
it the secret. One of another app, or a file that cannot be read, ends the start with the reason; the secret is in no log.

### What it stores

Every event is kept as it came (`events`); the tables `races`, `results`, `laps`, `standings` and `visits` are made
from it, and the rankings are views over those. So a ranking can be changed later and worked out again from the start.

- A result counts as a place when at least two racers of the race told the same.
- Times come from the players' games. The host's game flags what it doubts, and flagged results are left off the boards.
  That is not proof against a changed game: Time Trials' verified runs ([ob-server](ob-server.md)) are, these are not.
- No addresses are stored.

### Flooding

Infinity's rule for every game server (`crates/ob-records/src/flood.rs`). Every request a player makes comes out of one
token bucket: HTTP requests, the meeting server's requests (and its refused connections), and the relay's control
messages from an address its cookie proved. The bucket holds 300 and refills at 10 a second. A player signed in counts
by name; anybody else by address, and an address a player was signed in from in the last 10 minutes counts as that
player. The relayed game is not counted: each relay channel keeps its own byte budget.

A player is flooding when the bucket has stayed empty for 30 s (a pause long enough to refill 10 starts the clock
again). The episode ends when the bucket is back above 150. Normal play averages 1 or 2 requests a second, with bursts
of 10 to 17 and about 70 in the second after connecting.

`--flood MODE` or `OVERBRIGHT_FLOOD=MODE` (the flag wins):

- `watch` (the default): log only, refuse nothing.
- `enforce`: requests over the budget are refused (HTTP 429 `RATE_LIMITED`, the meeting server's `RateLimited`).
  When the flooding is sustained the player is out: their meeting server connections end with the words of
  `out_message` (why, and for how long; the game shows them), the relay stops forwarding for their addresses, and
  requests are refused (HTTP 429 `FLOODING` with `message` and `Retry-After`) for 10 minutes on strike 1, an hour on
  strike 2 and a day from strike 3 on (for staff to look at). Strikes count within a day and are kept in memory only.
- `off`: nothing is counted.

The log lines, one per episode:

```
flooding (watch only): would kick player=NAME address=IP seconds=30 calls=N rate=R/s busiest=KIND:N,KIND:N,KIND:N
flooding: kicked player=NAME address=IP seconds=30 calls=N rate=R/s busiest=… strike=1 out=600s
flooding ended: player=NAME address=IP seconds=S calls=N rate=R/s busiest=…
```

`player=-` is a player not signed in. `seconds`, `calls`, `rate` and `busiest` count from when the bucket ran empty.
The kinds are `events`, `board`, `month`, `player`, `health` (HTTP), `lookup`, `meet`, `register`, `malformed`,
`refused connection` (the meeting server) and `relay`.

Behind the TLS proxy every HTTP request comes from `127.0.0.1`: the proxy must add the player's address to
`X-Forwarded-For` (Caddy and nginx's usual `proxy_add_x_forwarded_for` do), and the last address there is the one
counted. A local request that names none is counted only by its player's name.

### Looking after it

```
ob-records backup copy.db --db records.db     # also while the server runs
ob-records export NAME --db records.db        # everything kept of a player
ob-records delete NAME --db records.db        # forget a player
```

Do not copy `records.db` by hand while the server runs: the newest writes are in the `-wal` file beside it.

## Tests

- `cargo test --release -p ob-infinity -p ob-records`: no game files needed.
- What a game finds on the live network, reading only: `cargo test --release -p ob-infinity what_the_network -- --ignored
  --nocapture`.
- `crates/ob-game-dev/src/tests/infinity_e2e.rs`: two whole games, a meeting server, a records server and stand-ins for
  Infinity's services in one process. It needs `NFSU2_ROOT`:
  `cargo test --release -p ob-game-dev --features dev-harness infinity`.
- Pictures of the menus, of made-up players: `game --shot infinity_home out.png`, and `infinity_lobbies`,
  `infinity_lobbies_long`, `infinity_friends`, `infinity_invitations`, `infinity_record`.

The stand-ins answer as the services' code did when they were written. `crates/ob-infinity/tests/live.rs` asks the services'
own programs instead: sign-in, friends, a listed lobby, an invitation, a token, a record. Run on this computer Beholder
(`BEHOLDER_BIND`, `BEHOLDER_GAMES=deploy/infinity/beholder-game.toml`), the Identity Provider (`server identity`, with a
new registry file) and `ob-records`, give their addresses in `OB_LIVE_BEHOLDER`, `OB_LIVE_IDENTITY` and `OB_LIVE_RECORDS`, and
run `cargo test --release -p ob-infinity --test live -- --ignored`. With `ob-records --meeting` and its address in
`OB_LIVE_MEETING`, two whole games do the same from their menus: the game's test `a_lobby_on_the_services_themselves`,
run with `--ignored`. `a_lobby_with_another_release` puts one game beside the test binary of another release that runs it. All
make up gamertags, so they refuse any address that is not local.

What the live services need before players can use this is in [deploy/infinity](../../deploy/infinity/README.md).

## Releases

The Launcher installs a published release of this fork. `.github/workflows/infinity-release.yml` makes it on GitHub, never
on somebody's computer: a version tag (`v0.12.0`) builds the Linux and Windows archives with
`scripts/release/package.sh` ([building-releases.md](building-releases.md)), checks them and puts them, with
`SHA256SUMS`, in a draft release that a person looks at and publishes. Started by hand (`workflow_dispatch`) it builds and
checks the same and publishes nothing. It has no game files, so the checks that need them are skipped.

`infinity.json`, at the top of the repository, goes out with every release: the Launcher reads from it how to install and start
the game. The Linux archive goes out twice, as a ZIP for the Launcher and as the tar.gz Overbright's own launcher updates
itself with.

The Launcher reads the installed release from `VERSION` in the package and offers Join only for lobbies of that version. In
the game's own list, a lobby of an older release that plays the same can be joined too: `PLAYS_AS` in
`crates/ob-infinity/src/lib.rs` names them. Empty it when a release changes the protocol or the play.

The version tags are this fork's own. Upstream has tags of the same names on other commits, so fetch upstream with
`--no-tags`, and never move a published tag.
