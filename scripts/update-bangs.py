"""Regenerate src/bangs.deflate with Python 3.11 or newer.

Run `python scripts/update-bangs.py` to download the pinned Kagi snapshot,
or pass a path to that snapshot's bangs.json to regenerate from a local copy.
To update the snapshot, change REVISION to the commit to import, run the
script, and update the count in the tests and docs. Builds use the checked-in
output and never download the list.
"""

import argparse
import json
from pathlib import Path
import re
from urllib.parse import parse_qs, urlsplit
from urllib.request import urlopen
import zlib


REVISION = "df4ea3421ff134caa411bc0774c94e13ae497fbd"
SOURCE = f"https://raw.githubusercontent.com/kagisearch/bangs/{REVISION}/data/bangs.json"
OUTPUT = Path(__file__).resolve().parents[1] / "src" / "bangs.deflate"
LIST_SEPARATOR = "\x1f"
# Marks a search on the user's search_url. Keep in step with WEB in src/bangs.rs.
WEB = "web:"

# Preserve Wisp's original selection and its order for suggestion ties.
PREFERRED = """
g dax b wikipedia wde yt gh gmap osm a ebay reddit x facebook ig li pin
tiktok spotify netflix twitchc imdb rottentomatoes lbx goodreads gen ov
javascript npmjs cargo docsrs pypi msdn archlinuxit aur hn gi gnews gs gsch arx
gten deepl leo dcc dic wtionary ud wa perplexity chatgpt claude brave ec steam
book yelp
""".split()


def host_is_valid(host):
    return (
        "{{{" not in host
        and not re.search(r"[/\?#@\\\s]", host)
        and any(char not in ".:" for char in host)
    )


def url_host(url):
    scheme, separator, rest = url.partition("://")
    if separator and scheme.lower() in ("http", "https"):
        return re.split(r"[/\?#]", rest, maxsplit=1)[0]
    return ""


def row(bang, rank):
    trigger, aliases = bang["t"], bang.get("ts", [])
    if any(not word or any(char.isspace() for char in word) for word in [trigger, *aliases]):
        raise ValueError("invalid trigger")

    url, domain, flags = bang["u"], bang["d"], bang.get("fmt")
    snap = bang.get("ad", "")
    # Regex templates and substitutions in host names need Kagi to expand.
    if bang.get("x") or "{{{" in url_host(url):
        raise ValueError("needs Kagi to expand")
    if url.startswith("/"):
        # Kagi's own site searches, such as `{{{s}}} site:4chan.org`, become
        # the same search on the user's search_url, without a Kagi account.
        parts = urlsplit(url)
        query = parse_qs(parts.query, keep_blank_values=True).get("q", [""])[0]
        if parts.path != "/search" or "{{{s}}}" not in query:
            raise ValueError("a Kagi page")
        url = WEB + " ".join(query.split())
        site = re.search(r"site:(\S+)", query)
        if site:
            domain = re.sub(r"^https?://", "", site.group(1)).split("/", 1)[0]
        flags = None
    elif "{{{s}}}" not in url:
        # A fixed destination should open the same page with or without a query.
        flags = []

    # Wisp opens snap domains as hosts. Some upstream values include a path.
    snap = snap.split("/", 1)[0]
    if not url.startswith(WEB) and not host_is_valid(url_host(url)) or (snap and not host_is_valid(snap)):
        raise ValueError("invalid URL or snap domain")

    fields = [trigger, bang["s"], domain, url, snap, *aliases, *(flags or [])]
    if any(re.search(r"[\t\r\n\x1f]", field) for field in fields):
        raise ValueError("field contains a delimiter")

    # '-' means the default flags. An empty field means an explicit empty list.
    return "\t".join([
        trigger, bang["s"], domain, url, snap, LIST_SEPARATOR.join(aliases),
        "-" if flags is None else LIST_SEPARATOR.join(flags),
        "" if rank is None else str(rank),
    ])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("json", nargs="?", type=Path)
    args = parser.parse_args()
    if args.json:
        data = json.loads(args.json.read_bytes())
    else:
        with urlopen(SOURCE, timeout=30) as response:
            data = json.load(response)

    preferred = {trigger: rank for rank, trigger in enumerate(PREFERRED)}
    rows = []
    triggers = 0
    # Keep upstream order so Wisp can give a repeated trigger to its first owner.
    for bang in data:
        try:
            rows.append(row(bang, preferred.get(bang["t"])))
            triggers += 1 + len(bang.get("ts", []))
        except ValueError as error:
            print(f"Skipping {bang['t']!r}: {error}")

    payload = "\n".join([f"{len(rows)}\t{triggers}", *rows]).encode("utf-8")
    compressed = zlib.compress(payload, level=9, wbits=-15)
    OUTPUT.write_bytes(compressed)
    print(f"{len(rows):,} of {len(data):,} bangs, {len(compressed):,} bytes")


if __name__ == "__main__":
    main()
