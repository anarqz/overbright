#!/usr/bin/env python3
"""No game server's address in what players get (docs/developing/infinity.md, "Where the servers are"): which servers there
are is Beholder's list alone to say, so one can move without a new release.

  addresses.py PATH...     files, folders, and archives (.zip, .tar.gz: every file in them)

Exit 0: none has one. 1: each one found, with its file. Python 3 standard library only.
"""
import ipaddress
import json
import re
import sys
import tarfile
import zipfile
from pathlib import Path

A_HOST = re.compile(rb"(?i)([a-z0-9-]+(?:\.[a-z0-9-]+)*)\.(?:infinitymp|anarqz)\.dev(?![a-z0-9-])")
# Infinity's own two services, which every game has: accounts, and the list of servers.
SERVICES = (b"id", b"beholder")
# What a compiler makes of those two names: it compares a text 16 bytes at a time and keeps the end of it as a constant of
# its own ("d.infinitymp.dev", "r.infinitymp.dev"). In a Linux build the first may stand right behind two constants of
# Rust's hash tables ("uespemos", "arenegyl"): together they read as this one name. Exactly these, nothing like them.
PIECES = (b"d", b"r", b"uespemosarenegyld")
# A public IPv4 address as a server has it: http://... or with a port.
AN_ADDRESS = re.compile(rb"(?i)(https?://)?(?<![\d.])(\d{1,3}(?:\.\d{1,3}){3})(?![\d.])(:\d{2,5}(?!\d))?")
# The system is asked which way out it has to this one, and nothing is sent there.
NOT_SERVERS = (b"1.1.1.1:80",)
UTF_16 = re.compile(rb"(?:[\x20-\x7e]\0){7,}")


def public(ip):
    try:
        ip = ipaddress.ip_address(ip.decode())
        return ip.is_global and not ip.is_multicast
    except ValueError:  # 1.2.3.400
        return False


def servers(data):
    """The game servers that `data` names, also in UTF-16."""
    found = set()
    for text in [data, *(m[0][::2] for m in UTF_16.finditer(data))]:
        found |= {m[0] for m in A_HOST.finditer(text) if m[1].lower() not in SERVICES + PIECES}
        found |= {m[0] for m in AN_ADDRESS.finditer(text) if (m[1] or m[3]) and m[0] not in NOT_SERVERS and public(m[2])}
    return sorted(n.decode() for n in found)


def without_the_exception(name, data):
    """THE ONE EXCEPTION, for now: `rooms.records` in infinity.json. The Launchers up to 0.2.1 know where a game's records are
    from there only. Once nobody has those, the entry goes, and this function with it."""
    if Path(name).name != "infinity.json":
        return data
    try:
        said = json.loads(data)
        del said["rooms"]["records"]
    except (ValueError, KeyError, TypeError):
        return data
    return json.dumps(said).encode()


def files(path):
    p = Path(path)
    if p.is_dir():
        for f in sorted(x for x in p.rglob("*") if x.is_file()):
            yield str(f), f.read_bytes()
    elif p.name.endswith(".zip"):
        with zipfile.ZipFile(p) as z:
            yield from ((f"{p.name}: {i.filename}", z.read(i)) for i in z.infolist() if not i.is_dir())
    elif p.name.endswith((".tar.gz", ".tgz")):
        with tarfile.open(p) as t:
            yield from ((f"{p.name}: {m.name}", t.extractfile(m).read()) for m in t if m.isfile())
    else:
        yield str(p), p.read_bytes()


def try_itself():
    """Before every run: a check that finds nothing any more would say ok."""
    for bad in ("https://play.infinitymp.dev", "a.b.ANARQZ.dev:7000", "play.id.infinitymp.dev", "http://9.9.9.9/x", "9.9.9.9:27021",
                "1.1.1.1:8080", "arenegyld.infinitymp.dev", "xuespemosarenegyld.infinitymp.dev"):
        for data in (bad.encode(), f"\0{bad}\0".encode("utf-16-le"), b"x\0" + bad.encode("utf-16-le")):
            assert servers(data), (bad, data)
    for good in ("https://id.infinitymp.dev https://beholder.infinitymp.dev/v2 https://id.anarqz.dev", "https://infinitymp.dev/x",
                 "http://127.0.0.1:7999", "192.168.1.20:27020", "239.255.255.250:1900", "203.0.113.5:27020", "0.0.0.0:0", "version 9.9.9.9", "1.1.1.1:80",
                 "d.infinitymp.dev", "uespemosarenegyld.infinitymp.dev"):
        assert not servers(good.encode()), good
    entry = b'{"rooms": {"records": "https://play.infinitymp.dev"}, "x": "%s"}'
    assert not servers(without_the_exception("infinity.json", entry % b""))
    assert servers(without_the_exception("infinity.json", entry % b"https://play.infinitymp.dev")), "that entry alone"
    assert servers(without_the_exception("other.json", entry % b"")), "that file alone"


def main(paths):
    if not paths:
        print(__doc__, file=sys.stderr)
        return 2
    try_itself()
    count = bad = 0
    for path in paths:
        for name, data in files(path):
            count += 1
            if found := servers(without_the_exception(name, data)):
                bad += 1
                print(f"FAIL  {name}: a game server's address: {', '.join(found)}")
    if not count:
        print("FAIL  no file to look at")
        return 1
    if not bad:
        print(f"ok    no game server's address in {count} file(s)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
