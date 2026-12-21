#!/usr/bin/env python3
"""Copy the subset of a skill pack Caudra embeds from an upstream checkout into <crate>/upstream.

`<crate>/pack.json` says what to copy: each root's files and trees, where they land, and which
directories and suffixes to leave out. The copy is verbatim apart from one rewrite: a relative
Markdown link to a file the copy moved points at its new place, and one to a file the copy leaves
out points at that file on GitHub instead. A pack whose `pack.json` sets `change_notice`, because
its license asks every modified file to say so, gets that notice at the top of each file the
rewrite changed. The manifest hashes every stored file, and under `sources` the raw upstream bytes
of each file the rewrite changed. Ported scripts are left out and recorded by hash, so a sync that
changes one names the Rust port to revisit, and an added or changed file without a translation is
named for a look.

<crate>/translated/ holds the Caudra translation of every file that names another harness's
vocabulary, each recorded with the hash of the upstream file it was translated from. A sync names
every translation whose upstream file changed or went away. `--mark` records a finished
translation, and adds the `change_notice` to it when it differs from its upstream file. The
`.caudra/skills/skillpack-translate` skill says how to translate.
"""

import argparse
import hashlib
import json
import posixpath
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKS = {
    "pstack": "caudra-pstack",
    "mattpocock": "caudra-mattpocock",
    "emil": "caudra-emil",
    "knowledge-work": "caudra-knowledge-work",
}
PACK_FILE = "pack.json"
MANIFEST_FILE = "upstream.json"
TRANSLATIONS_FILE = "translations.json"
LINK = re.compile(r"\]\(([^)\s]+)\)")
URL_SCHEME = re.compile(r"^[a-z][a-z0-9+.-]*:", re.IGNORECASE)
FRONTMATTER_FENCE = "---\n"
FRONTMATTER_END = "\n---"
HASH_COMMENT = ("# ", "")
HTML_COMMENT = ("<!-- ", " -->")
COMMENTS = {
    ".md": HTML_COMMENT,
    ".html": HTML_COMMENT,
    ".py": HASH_COMMENT,
    ".yaml": HASH_COMMENT,
    ".txt": HASH_COMMENT,
}
PROLOGUE = re.compile(r"#!|<!doctype", re.IGNORECASE)


@dataclass
class Pack:
    name: str
    crate: str
    config: dict

    @property
    def dest(self) -> Path:
        return ROOT / self.crate / "upstream"

    @property
    def manifest(self) -> Path:
        return self.dest / MANIFEST_FILE

    @property
    def translated(self) -> Path:
        return ROOT / self.crate / "translated"

    @property
    def translations(self) -> Path:
        return self.translated / TRANSLATIONS_FILE


def load_pack(name: str) -> Pack:
    crate = PACKS[name]
    return Pack(name, crate, json.loads((ROOT / crate / PACK_FILE).read_text()))


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256(path: Path) -> str:
    return sha256_bytes(path.read_bytes())


def join(*parts: str) -> str:
    return posixpath.normpath(posixpath.join(*parts)) if any(parts) else ""


def wanted(pack: Pack, relative: Path) -> bool:
    return not set(pack.config["skipped_parts"]).intersection(
        relative.parts
    ) and relative.suffix in set(pack.config["text_suffixes"])


def copied_files(pack: Pack, source: Path) -> dict[str, str]:
    """Every file to copy, from its path in the checkout to its path under upstream/."""
    files: dict[str, str] = {}
    for root in pack.config["roots"]:
        origin, target = root["from"], root["to"]
        base = source / origin
        if not base.is_dir():
            raise FileNotFoundError(base)
        for name in root.get("files", []):
            files[join(origin, name)] = join(target, name)
        for tree in root.get("trees", []):
            if not (base / tree).is_dir():
                raise FileNotFoundError(base / tree)
            for path in sorted((base / tree).rglob("*")):
                relative = path.relative_to(base)
                if path.is_file() and wanted(pack, relative):
                    files[join(origin, relative.as_posix())] = join(
                        target, relative.as_posix()
                    )
    return files


def rewrite_links(
    pack: Pack, text: str, path: str, files: dict[str, str], source: Path
) -> str:
    scope = pack.config.get("link_scope", "")
    github = pack.config["repository"]

    def replace(match: re.Match[str]) -> str:
        href = match.group(1)
        target = re.sub(r"[#?].*", "", href)
        if not target or URL_SCHEME.match(target):
            return match.group(0)
        resolved = join(posixpath.dirname(path), target)
        inside = posixpath.relpath(resolved, scope or ".")
        if inside.startswith("..") or not (source / resolved).exists():
            return match.group(0)
        suffix = href[len(target) :]
        moved = files.get(resolved) or next(
            (
                dest[: -len(origin) + len(resolved)]
                for origin, dest in files.items()
                if origin.startswith(f"{resolved}/")
                and dest.endswith(origin[len(resolved) :])
            ),
            None,
        )
        if moved is None:
            kind = "tree" if (source / resolved).is_dir() else "blob"
            return f"]({github}/{kind}/main/{resolved}{suffix})"
        here = posixpath.dirname(files[path])
        if join(here, target) == moved:
            return match.group(0)
        return f"]({posixpath.relpath(moved, here or '.')}{suffix})"

    return LINK.sub(replace, text)


def commit_of(source: Path) -> str:
    result = subprocess.run(
        ["git", "-C", str(source), "rev-parse", "HEAD"],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout.strip()


def previous_manifest(pack: Pack) -> dict:
    if not pack.manifest.exists():
        return {"files": {}}
    return json.loads(pack.manifest.read_text())


def sync(pack: Pack, source: Path) -> int:
    previous = previous_manifest(pack)
    files = copied_files(pack, source)
    contents: dict[str, bytes] = {}
    sources: dict[str, str] = {}
    for origin_path, dest_path in files.items():
        origin = source / origin_path
        data = origin.read_bytes()
        if origin_path.endswith(".md"):
            text = data.decode()
            rewritten = rewrite_links(pack, text, origin_path, files, source)
            if rewritten != text:
                sources[dest_path] = sha256_bytes(data)
                notice = pack.config.get("change_notice")
                if notice:
                    rewritten = with_change_notice(dest_path, rewritten, notice)
                data = rewritten.encode()
        contents[dest_path] = data
    entries = {name: sha256_bytes(data) for name, data in contents.items()}

    ported = pack.config.get("ported_scripts", {})
    scripts = {
        name: sha256(source / ported["root"] / name) for name in ported.get("files", [])
    }
    for tree in ported.get("trees", []):
        root = source / ported["root"]
        if not (root / tree).is_dir():
            raise FileNotFoundError(root / tree)
        for path in sorted((root / tree).rglob("*.ts")):
            relative = path.relative_to(root)
            if not {"test", "node_modules"}.intersection(relative.parts):
                scripts[relative.as_posix()] = sha256(path)
    version_from = pack.config.get("version_from")
    version = (
        json.loads((source / version_from).read_text())["version"]
        if version_from
        else ""
    )
    manifest = {
        "repository": pack.config["repository"],
        "commit": commit_of(source),
        "version": version,
        "files": entries,
    }
    if sources:
        manifest["sources"] = sources
    if scripts:
        manifest["ported_scripts"] = scripts
    if pack.dest.exists():
        shutil.rmtree(pack.dest)
    pack.dest.mkdir(parents=True)
    for name, data in contents.items():
        target = pack.dest / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
    pack.manifest.write_text(json.dumps(manifest, indent=2) + "\n")
    before = previous.get("ported_scripts", {})
    changed = sorted(
        name
        for name in before.keys() | scripts.keys()
        if before.get(name) != scripts.get(name)
    )
    print(f"{pack.name} {version}: {len(entries)} files")
    for name in changed:
        print(
            f"PORT {name} changed upstream; update its Rust port in {pack.crate}/src/scripts"
        )
    stale = stale_translations(pack, entries) + untranslated_changes(
        pack, previous["files"], entries
    )
    for line in stale:
        print(line)
    print(
        f"Then run `cargo test -p {pack.crate} --lib`: it lists every page that still names "
        "another harness's vocabulary."
    )
    return 1 if changed or stale else 0


def recorded_translations(pack: Pack) -> dict[str, str]:
    if not pack.translations.exists():
        return {}
    return json.loads(pack.translations.read_text())["files"]


def stale_translations(pack: Pack, entries: dict[str, str]) -> list[str]:
    lines = []
    for name, digest in sorted(recorded_translations(pack).items()):
        if name not in entries:
            lines.append(
                f"ORPHAN {name}: upstream removed it; delete or move the translation"
            )
        elif entries[name] != digest:
            lines.append(
                f"TRANSLATE {name}: upstream changed; see `git diff -- {pack.crate}/upstream/{name}`"
            )
    return lines


def untranslated_changes(
    pack: Pack, before: dict[str, str], entries: dict[str, str]
) -> list[str]:
    recorded = recorded_translations(pack)
    return [
        f"NEW {name}: upstream added or changed it; translate it if the check names it"
        for name, digest in sorted(entries.items())
        if name not in recorded and before.get(name) != digest
    ]


def body_start(text: str) -> int:
    """Where a Markdown page's body starts: after its frontmatter and the blank lines that
    follow, as `caudra-skillpack` reads it."""
    if not text.startswith(FRONTMATTER_FENCE):
        return 0
    end = text.find(FRONTMATTER_END, len(FRONTMATTER_FENCE))
    if end < 0:
        return 0
    after = text[end + len(FRONTMATTER_END) :]
    return len(text) - len(after.lstrip("\n"))


def with_change_notice(name: str, text: str, notice: str) -> str:
    """`text` with `notice` at its top in the file's own comment syntax: a Markdown page's first
    body line, which the loader drops when it serves the page, and any other file's first line
    after a shebang or doctype."""
    suffix = Path(name).suffix
    if suffix not in COMMENTS:
        raise ValueError(f"{name}: no comment syntax for the change notice")
    if notice in text:
        return text
    opener, closer = COMMENTS[suffix]
    line = f"{opener}{notice}{closer}\n"
    if suffix == ".md":
        start = body_start(text)
        head = text[:start]
        if head and not head.endswith("\n"):
            head += "\n"
        return f"{head}{line}\n{text[start:]}"
    first, newline, rest = text.partition("\n")
    if PROLOGUE.match(first):
        return f"{first}{newline}{line}{rest}"
    return line + text


def add_change_notice(pack: Pack, name: str) -> None:
    notice = pack.config.get("change_notice")
    translation = pack.translated / name
    data = translation.read_bytes()
    if notice and data != (pack.dest / name).read_bytes():
        translation.write_bytes(
            with_change_notice(name, data.decode(), notice).encode()
        )


def mark(pack: Pack, names: list[str]) -> int:
    entries = json.loads(pack.manifest.read_text())["files"]
    recorded = recorded_translations(pack)
    for name in names:
        if not (pack.translated / name).is_file() and name in recorded:
            del recorded[name]
            continue
        if not (pack.translated / name).is_file():
            print(f"no translation at {pack.crate}/translated/{name}", file=sys.stderr)
            return 1
        if name not in entries:
            print(f"no upstream file {name} in {MANIFEST_FILE}", file=sys.stderr)
            return 1
        try:
            add_change_notice(pack, name)
        except ValueError as error:
            print(error, file=sys.stderr)
            return 1
        recorded[name] = entries[name]
    pack.translations.parent.mkdir(parents=True, exist_ok=True)
    pack.translations.write_text(
        json.dumps({"files": dict(sorted(recorded.items()))}, indent=2) + "\n"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pack", choices=sorted(PACKS), help="the pack to sync")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument(
        "--source", type=Path, help="a checkout of the pack's repository"
    )
    action.add_argument(
        "--mark",
        nargs="+",
        metavar="PATH",
        help="record reviewed translations or forget deleted overlays, such as skills/tdd/SKILL.md",
    )
    args = parser.parse_args()
    pack = load_pack(args.pack)
    if args.mark:
        return mark(pack, args.mark)
    return sync(pack, args.source.resolve())


if __name__ == "__main__":
    sys.exit(main())
