#!/usr/bin/env python3
"""Writes catalogames' listing of Steam's catalogue with its codes spelled out: the form of
examples/data/steam-games-excerpt.tsv. catalogames packs its listing (data/steam/steam-games.tsv)
into numbers that stand for names, bit masks, base 36 and one-digit triples, which is a squeeze of
its own; this writes the same rows in the same order with every code replaced by what it stands
for, so what orimoji is measured on is the catalogue rather than catalogames' packing of it.

Run: python3 tools/steam_uncompressed.py ../catalogames 400 > examples/data/steam-games-excerpt.tsv
for the first 400 rows, or leave the count out for all of them.

Where the names come from:
- tags and store features: catalogames' own tables, src/store_inventory/steam/tags.rs and
  categories.rs, which it fetches from Valve before every sweep;
- review bands: catalogames' `Rating` (src/inventory/steam/mod.rs), Steam's own wording;
- languages: Valve's `elanguage` numbers as the Steam client defines them (steamui/library.js, the
  constants its language-code switch returns "english" ... "malay" for), named as the client's
  English localization names them (steamui/localization/shared_english-json.js, `Language_<code>`);
- verdicts: the client's own enums and English labels, Unknown, Unsupported, Playable, Verified
  for the Deck, the Steam Frame and the Steam Machine, and Unknown, Unsupported, Compatible for
  SteamOS.
"""
import re
import sys
from pathlib import Path

TYPES = {"0": "game", "11": "music", "14": "advertising"}
BANDS = [
    "Too Few Reviews", "Overwhelmingly Negative", "Very Negative", "Negative", "Mostly Negative",
    "Mixed", "Mostly Positive", "Positive", "Very Positive", "Overwhelmingly Positive",
]
SYSTEMS = ["Windows", "macOS", "Linux"]
VERDICTS = ["Unknown", "Unsupported", "Playable", "Verified"]
STEAMOS = ["Unknown", "Unsupported", "Compatible"]
# By `elanguage`, 0 upward.
LANGUAGES = [
    "English", "German", "French", "Italian", "Korean", "Spanish - Spain", "Chinese - Simplified",
    "Chinese - Traditional", "Russian", "Thai", "Japanese", "Portuguese - Portugal", "Polish",
    "Danish", "Dutch", "Finnish", "Norwegian", "Swedish", "Hungarian", "Czech", "Romanian",
    "Turkish", "Portuguese - Brazil", "Bulgarian", "Greek", "Arabic", "Ukrainian",
    "Spanish - Latin America", "Vietnamese", "SteamChina - Simplified Chinese", "Indonesian",
    "Malay",
]
BASE36 = "0123456789abcdefghijklmnopqrstuvwxyz"
BASE64 = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz+/"
COLUMNS = (
    "app_id type band approval reviews released os vr early deck steamos frame machine "
    "lang_ui lang_audio lang_subs tags incl feats devs pubs name"
).split()

HEADER = """\
# {columns}
# Steam's catalogue as IStoreBrowseService/GetItems/v1 reported it on 2026-09-26, as seen from CA,
# PL, ZA, IL, IN, JP, AU, BR and unioned, since Steam sells a different catalogue in each. This is
# catalogames' listing of it (data/steam/steam-games.tsv) with every code that file packs spelled
# out by orimoji's tools/steam_uncompressed.py: the same rows in the same order, by app_id
# ascending. {count}
# Any cell but app_id may be `?`, unknown. An empty list is a known none.
#
# type       game, music or advertising (Steam's gift cards)
# band       Steam's review band; Too Few Reviews when it names none
# approval   percent of those reviews that are positive
# reviews    how many reviews that is. All three count reviews in every language, but only those
#            from copies bought on Steam
# released   YYYY-MM-DD out on that day; ~YYYY-MM-DD not out yet, planned for that day; TBA not
#            out yet, no date announced; X out, no date published
# os         the systems it runs on
# vr, early  1 when the store names a VR headset; 1 when the store marks it Early Access
# deck       Steam Deck: Verified, Playable, Unsupported or Unknown; frame and machine are the
#            same verdicts for the Steam Frame on its own and the Steam Machine, and steamos is
#            Compatible, Unsupported or Unknown
# lang_*     the languages of the Interface, Full Audio and Subtitles columns of a store page's
#            language table, in Valve's order. A language Valve gives only an additional-language
#            id, one Steam supports in games but not in its own interface, is missing from them
# tags       the player tags, strongest first, up to 20
# incl       the app ids Steam ties to this one through its store item, which need not be mutual
# feats      the features a store page lists, in the order of Valve's category ids. Valve gives
#            three names to two ids each: Steam Workshop, and the DualShock and DualSense
#            Controller Support
# devs, pubs names joined by `;`, since a studio name can contain a comma
"""


def table(path: Path, pattern: str) -> dict[int, str]:
    """`(id, … "name")` tuples from one of catalogames' generated tables."""
    found = {int(i): name for i, name in re.findall(pattern, path.read_text(encoding="utf-8"))}
    if not found:
        sys.exit(f"{path}: no table found")
    return found


def base36(text: str) -> int:
    value = 0
    for c in text:
        value = value * 36 + BASE36.index(c)
    return value


def nth(names: list[str], cell: str) -> str:
    if not (cell.isdigit() and int(cell) < len(names)):
        raise ValueError(f"{cell!r} is not one of {len(names)}")
    return names[int(cell)]


def listed(names: list[str], mask: int) -> str:
    if mask >> len(names):
        raise ValueError(f"bit {mask.bit_length() - 1} has no name")
    return ",".join(name for bit, name in enumerate(names) if mask >> bit & 1)


def spelled(cells: list[str], tags: dict[int, str], feats: dict[int, str]) -> list[str]:
    (app, kind, band, approval, reviews, released, os, vr, early, deck, compat, ui, audio, subs,
     tagids, incl, featids, devs, pubs, name) = cells

    def known(cell: str, spell) -> str:
        return cell if cell == "?" else spell(cell)

    def ids(cell: str, spell) -> str:
        return known(cell, lambda cell: ",".join(spell(base36(id)) for id in cell.split(",") if id))

    if compat != "?" and (len(compat) != 1 or compat not in BASE64):
        raise ValueError(f"compat {compat!r} is not one base-64 digit")
    bits = None if compat == "?" else BASE64.index(compat)
    verdicts = (["?"] * 3 if bits is None else
                [STEAMOS[bits & 3], VERDICTS[bits >> 2 & 3], VERDICTS[bits >> 4 & 3]])
    return [
        app, known(kind, TYPES.__getitem__), known(band, lambda cell: nth(BANDS, cell)),
        approval, reviews, released, known(os, lambda cell: listed(SYSTEMS, int(cell))), vr, early,
        known(deck, lambda cell: nth(VERDICTS, cell)), *verdicts,
        *(known(cell, lambda cell: listed(LANGUAGES, base36(cell))) for cell in (ui, audio, subs)),
        ids(tagids, tags.__getitem__), ids(incl, str), ids(featids, feats.__getitem__),
        devs, pubs, name,
    ]


def main(root: str, count: str | None = None) -> None:
    root = Path(root)
    steam = root / "src/store_inventory/steam"
    tags = table(steam / "tags.rs", r'\(\s*(\d+)\s*,\s*"((?:[^"\\]|\\.)*)"\s*\)')
    feats = table(steam / "categories.rs", r'\(\s*(\d+)\s*,\s*\d+\s*,\s*"((?:[^"\\]|\\.)*)"\s*\)')
    lines = (root / "data/steam/steam-games.tsv").read_text(encoding="utf-8").split("\n")
    assert lines[-1] == "", "the listing ends with a newline"
    every = [line.split("\t") for line in lines[:-1] if not line.startswith("#")]
    rows = every[: int(count)] if count else every
    what = f"The first {len(rows):,} of its {len(every):,} rows." if count else ""
    out = [HEADER.format(columns="\t".join(COLUMNS), count=what).replace(" \n", "\n")]
    for cells in rows:
        if len(cells) != 20:
            sys.exit(f"app {cells[0]}: {len(cells)} cells, not 20")
        try:
            out.append("\t".join(spelled(cells, tags, feats)) + "\n")
        except (KeyError, IndexError, ValueError) as why:
            sys.exit(f"app {cells[0]}: {why!r}")
    sys.stdout.write("".join(out))


if __name__ == "__main__":
    if not 2 <= len(sys.argv) <= 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
