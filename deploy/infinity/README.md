# Putting Overbright on Infinity

What the services need for this game, ready to copy. Steps 1 to 3 are live since 2026-12-19.
How it works is in [docs/developing/infinity.md](../../docs/developing/infinity.md).

1. **Beholder**: add `beholder-game.toml` to its `games.toml`. Until then public lobbies are refused and not listed; friends'
   lobbies work without it.
2. **Identity Provider**: add the line of `identity-game.toml`. Until then friends see the id, `overbright`, not the name.
3. **The server**: build `ob-records`, install it with `ob-records.service` (its `--url` is made up: put the server's own, as
   below), put a TLS proxy in front of `127.0.0.1:7300`, and open its meeting server's UDP port (27021) in the firewall. Back up with `ob-records backup`.
   It makes `infinity.key` and `infinity.key.network` beside the database (docs/developing/infinity.md, "The server"), and
   needs no secret. An update takes the place of the program alone: the same unit, database, `meeting.id` and ports.
   The proxy must pass the player's address in `X-Forwarded-For` for the flood rule (`--flood`, or
   `OVERBRIGHT_FLOOD=off|watch|enforce`; `watch` when unset; docs/developing/infinity.md, "Flooding").
4. **Privacy**: `privacy.md` is a draft for the network's privacy text. The owner approves it before records are kept.
5. **A release** of this fork, made on GitHub by its tag (docs/developing/infinity.md, "Releases"), since the Launcher
   installs a published package with its size and SHA-256.
6. **The Launcher** reads `infinity.json` at the top of this repository, which every release carries. The files in `launcher/`
   are for the Launcher from before that: a `data/games/overbright/` entry from `launcher/infinity.json` (fill in what is in
   capitals, and the size) and `launcher/recomplauncher.json`. The second differs from this repository's own: its setup step is
   `game --set-root`, which checks the player's folder and keeps it in the data folder, Play starts the game itself, and
   `overbright` is the front end behind the caret. It has no settings to translate; `tools/i18n/game_texts.py` writes its
   `en.lang`. It also needs the art (`cover`, `hero`, `logo`, `square`), which is not in this repository. The Launcher
   refuses the entry until size and SHA-256 are real. The Launcher's own session makes the commit there.

**`--url`** is the server's public address, `https://NAME`, **in lower case and without a slash at the end**, as Beholder's list
names it in `records`. The games ask for passes made out to that text in lower case, and the server compares it letter by
letter: with a capital in `--url` every pass is refused. NAME leads to this machine for HTTPS and for UDP 27021. An update leaves
the installed unit as it is, with its `--url`.

The releases up to 0.17.1 have the server's address in them. Later ones have none and find the server through the network
(docs/developing/infinity.md, "Where the servers are"). Before one of those goes out, two things must be live, or it can make no
lobbies and shows no record:

- Beholder's list of the game names the server in `records`;
- the server is an `ob-records` that tells `meeting` in `GET /v1/health`, started with `--meeting`.

Step 3 must come before 6: without the meeting server the game can make no lobbies.
