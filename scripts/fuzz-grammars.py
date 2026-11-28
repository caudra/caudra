import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HARNESS = ROOT / "scripts" / "grammar_fuzzer.c"
MANIFEST = ROOT / "workcell" / "crates" / "syntax-guest" / "Cargo.toml"
WORK = ROOT / "target" / "grammar-fuzz"
BUILD = WORK / "build"
RUNTIME_PACKAGE = "tree-sitter"
SKIPPED_DIRECTORIES = {"node_modules", ".git", "target"}
COMPILERS = (("clang-18", "clang++-18"), ("clang", "clang++"))
SANITIZERS = "fuzzer,address,undefined"
CFLAGS = (
    f"-fsanitize={SANITIZERS}",
    "-fno-sanitize-recover=undefined",
    "-fno-sanitize=function",
    "-fno-omit-frame-pointer",
    "-g",
    "-O1",
)
SYMBOL = re.compile(r"TSLanguage \*tree_sitter_(\w+)\(void\)")
LANGUAGE_VERSION = re.compile(r"#define LANGUAGE_VERSION (\d+)")
CORPUS_HEADER = re.compile(r"={3,}\S*\s*")
CORPUS_DIVIDER = re.compile(r"-{3,}\S*\s*")
EXECUTIONS = re.compile(r"stat::number_of_executed_units:\s*(\d+)")
ABI_MARKER = "grammar-fuzz: unsupported ABI"
NO_GRAMMARS = "found no grammars to fuzz"
ARTIFACT_KINDS = ("crash", "timeout", "leak", "oom")
FUZZER_FLAGS = ("-timeout=5", "-rss_limit_mb=2048", "-print_final_stats=1")
SEED_LIMIT = 64
SEED_BYTES = 4 * 1024
EXIT_GRACE_SECONDS = 300
FILE_TYPES_FALLBACK = {
    "astro": ["astro"],
    "elixir": ["ex", "exs"],
    "gleam": ["gleam"],
    "markdown": ["md"],
    "markdown_inline": ["md"],
    "nix": ["nix"],
    "objc": ["m", "h"],
    "proto": ["proto"],
    "sql": ["sql"],
    "starlark": ["bzl", "star", "BUILD", "WORKSPACE"],
    "swift": ["swift"],
    "tlaplus": ["tla"],
    "typescript": ["ts", "mts", "cts"],
    "tsx": ["tsx"],
    "typst": ["typ"],
}


@dataclass(frozen=True)
class Grammar:
    name: str
    symbol: str
    abi: int
    src: Path
    package: Path


@dataclass(frozen=True)
class Outcome:
    grammar: Grammar
    status: str
    executions: int
    findings: list[Path]
    log: Path
    binary: Path | None


def metadata(manifest: Path) -> dict:
    output = subprocess.check_output(
        [
            "cargo",
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--manifest-path",
            str(manifest),
        ],
        cwd=ROOT,
    )
    return json.loads(output)


def direct_dependencies(data: dict) -> list[dict]:
    """The packages the manifest's own package depends on, which are the runtime and the
    grammars the guest ships, leaving out what those depend on in turn."""
    packages = {package["id"]: package for package in data["packages"]}
    root = data["resolve"]["root"]
    node = next(node for node in data["resolve"]["nodes"] if node["id"] == root)
    return [packages[dependency] for dependency in node["dependencies"]]


def runtime_directory(packages: list[dict]) -> Path:
    runtimes = [
        Path(package["manifest_path"]).parent
        for package in packages
        if package["name"] == RUNTIME_PACKAGE
    ]
    if len(runtimes) != 1:
        raise SystemExit(
            f"expected one resolved {RUNTIME_PACKAGE} package, found {len(runtimes)}"
        )
    return runtimes[0]


def parser_sources(package: Path) -> list[Path]:
    found = []
    for directory, children, files in os.walk(package):
        children[:] = [name for name in children if name not in SKIPPED_DIRECTORIES]
        if Path(directory).name == "src" and "parser.c" in files:
            found.append(Path(directory) / "parser.c")
    return sorted(found)


def grammars_in(package: Path) -> list[tuple[str, int, Path]]:
    found = []
    for parser in parser_sources(package):
        text = parser.read_text(errors="replace")
        symbol = SYMBOL.search(text)
        version = LANGUAGE_VERSION.search(text)
        if symbol and version:
            found.append((symbol.group(1), int(version.group(1)), parser.parent))
    return found


def discover(packages: list[Path]) -> list[Grammar]:
    """Every grammar in `packages`, refusing a package that holds none, and no packages, so a
    grammar packaged in a layout this script does not read fails the run instead of going
    unfuzzed."""
    grammars: list[Grammar] = []
    names: set[str] = set()
    for package in packages:
        found = grammars_in(package)
        if not found:
            raise SystemExit(
                f"{package} holds no grammar this script recognises: a src/parser.c "
                "defining tree_sitter_<name>() and LANGUAGE_VERSION"
            )
        for symbol, abi, src in found:
            name = symbol if symbol not in names else f"{symbol}@{package.name}"
            names.add(name)
            grammars.append(Grammar(name, symbol, abi, src, package))
    if not grammars:
        raise SystemExit(NO_GRAMMARS)
    return grammars


def digest(*parts: object) -> str:
    return hashlib.sha256("\0".join(map(str, parts)).encode()).hexdigest()[:12]


def toolchain() -> tuple[str, str]:
    for c_compiler, cxx_compiler in COMPILERS:
        c_path, cxx_path = shutil.which(c_compiler), shutil.which(cxx_compiler)
        if c_path and cxx_path:
            return c_path, cxx_path
    raise SystemExit("grammar fuzzing needs clang 18 with compiler-rt (libFuzzer)")


def newest(directory: Path) -> float:
    return max(path.stat().st_mtime for path in directory.rglob("*") if path.is_file())


def compile_object(
    compiler: str, source: Path, output: Path, extra: list[str], changed: float
) -> Path:
    if output.exists() and output.stat().st_mtime >= changed:
        return output
    output.parent.mkdir(parents=True, exist_ok=True)
    staged = output.with_suffix(".tmp.o")
    subprocess.run(
        [compiler, *CFLAGS, *extra, "-c", str(source), "-o", str(staged)],
        check=True,
        capture_output=True,
        text=True,
    )
    staged.replace(output)
    return output


def build_runtime(compilers: tuple[str, str], runtime: Path) -> Path:
    output = BUILD / f"runtime-{digest(runtime, CFLAGS)}.o"
    includes = [f"-I{runtime / 'include'}", f"-I{runtime / 'src'}"]
    return compile_object(
        compilers[0], runtime / "src" / "lib.c", output, includes, newest(runtime)
    )


def build_fuzzer(
    grammar: Grammar, compilers: tuple[str, str], runtime: Path, runtime_object: Path
) -> Path:
    directory = BUILD / f"{grammar.name}-{digest(grammar.src, runtime, CFLAGS)}"
    includes = [f"-I{grammar.src}", f"-I{runtime / 'include'}"]
    changed = newest(grammar.src)
    objects = [
        compile_object(
            compilers[0],
            HARNESS,
            directory / "harness.o",
            [*includes, f"-DGRAMMAR_FN=tree_sitter_{grammar.symbol}"],
            HARNESS.stat().st_mtime,
        ),
        compile_object(
            compilers[0],
            grammar.src / "parser.c",
            directory / "parser.o",
            includes,
            changed,
        ),
    ]
    scanners = [grammar.src / name for name in ("scanner.c", "scanner.cc")]
    scanners = [scanner for scanner in scanners if scanner.exists()]
    for scanner in scanners:
        compiler = compilers[1] if scanner.suffix == ".cc" else compilers[0]
        objects.append(
            compile_object(
                compiler, scanner, directory / f"{scanner.name}.o", includes, changed
            )
        )
    linker = compilers[1] if any(s.suffix == ".cc" for s in scanners) else compilers[0]
    binary = directory / "fuzzer"
    linked = max(path.stat().st_mtime for path in [*objects, runtime_object])
    if not binary.exists() or binary.stat().st_mtime < linked:
        subprocess.run(
            [
                linker,
                *CFLAGS,
                *map(str, objects),
                str(runtime_object),
                "-o",
                str(binary),
            ],
            check=True,
            capture_output=True,
            text=True,
        )
    return binary


def corpus_examples(text: str) -> Iterator[bytes]:
    lines = text.splitlines()
    headers = [
        index for index, line in enumerate(lines) if CORPUS_HEADER.fullmatch(line)
    ]
    for close, following in zip(headers[1::2], [*headers[2::2], len(lines)]):
        body = lines[close + 1 : following]
        dividers = [
            index for index, line in enumerate(body) if CORPUS_DIVIDER.fullmatch(line)
        ]
        if dividers:
            yield "\n".join(body[: dividers[-1]]).strip("\n").encode()


def corpus_seeds(grammar: Grammar) -> list[bytes]:
    for directory in (grammar.src.parent, grammar.package):
        corpus = directory / "test" / "corpus"
        if corpus.is_dir():
            return [
                example
                for path in sorted(corpus.rglob("*.txt"))
                for example in corpus_examples(path.read_text(errors="replace"))
            ]
    return []


def file_types(grammar: Grammar) -> list[str]:
    for directory in (grammar.src.parent, grammar.package):
        config = directory / "tree-sitter.json"
        if not config.is_file():
            continue
        for entry in json.loads(config.read_text()).get("grammars", []):
            path = (directory / entry.get("path", ".")).resolve()
            if (
                path == grammar.src.parent.resolve()
                or entry.get("name") == grammar.symbol
            ):
                return entry.get("file-types") or []
    return FILE_TYPES_FALLBACK.get(grammar.symbol, [])


def tracked_files() -> list[Path]:
    output = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT)
    return [ROOT / name for name in output.decode().split("\0") if name]


def repository_seeds(grammar: Grammar, tracked: list[Path]) -> list[bytes]:
    types = file_types(grammar)
    matching = [
        path
        for path in tracked
        if any(path.name == kind or path.name.endswith(f".{kind}") for kind in types)
        and path.is_file()
    ]
    sample = matching[:: max(1, len(matching) // SEED_LIMIT)][:SEED_LIMIT]
    return [path.read_bytes() for path in sample]


def write_seeds(grammar: Grammar, tracked: list[Path]) -> Path:
    seeds = WORK / grammar.name / "seeds"
    shutil.rmtree(seeds, ignore_errors=True)
    seeds.mkdir(parents=True)
    examples = corpus_seeds(grammar) or repository_seeds(grammar, tracked)
    for example in examples:
        seed = example[:SEED_BYTES]
        (seeds / hashlib.sha1(seed).hexdigest()).write_bytes(seed)
    return seeds


def artifacts(findings: Path) -> dict[Path, int]:
    return {
        path: path.stat().st_mtime_ns
        for path in findings.iterdir()
        if path.name.startswith(ARTIFACT_KINDS)
    }


def fuzz(
    grammar: Grammar,
    compilers: tuple[str, str],
    runtime: Path,
    runtime_object: Path,
    tracked: list[Path],
    seconds: int,
) -> Outcome:
    work = WORK / grammar.name
    log = work / "fuzz.log"
    findings = work / "findings"
    corpus = work / "corpus"
    for directory in (findings, corpus):
        directory.mkdir(parents=True, exist_ok=True)
    try:
        binary = build_fuzzer(grammar, compilers, runtime, runtime_object)
    except subprocess.CalledProcessError as error:
        log.write_text(error.stderr or "")
        return Outcome(grammar, "build failed", 0, [], log, None)
    seeds = write_seeds(grammar, tracked)
    before = artifacts(findings)
    with log.open("w") as output:
        result = subprocess.run(
            [
                str(binary),
                f"-max_total_time={seconds}",
                *FUZZER_FLAGS,
                f"-artifact_prefix={findings}/",
                str(corpus),
                str(seeds),
            ],
            stdout=output,
            stderr=subprocess.STDOUT,
            timeout=seconds + EXIT_GRACE_SECONDS,
            check=False,
        )
    text = log.read_text(errors="replace")
    executions = sum(int(count) for count in EXECUTIONS.findall(text))
    new = sorted(
        path
        for path, written in artifacts(findings).items()
        if before.get(path) != written
    )
    if ABI_MARKER in text:
        status = f"ABI {grammar.abi} unsupported"
    elif new:
        status = "findings"
    elif result.returncode:
        status = f"exit {result.returncode}"
    else:
        status = "ok"
    return Outcome(grammar, status, executions, new, log, binary)


def report(outcomes: list[Outcome]) -> bool:
    width = max([len("grammar"), *(len(outcome.grammar.name) for outcome in outcomes)])
    print(f"{'grammar':<{width}}  {'status':<20}  {'execs':>12}  findings")
    for outcome in outcomes:
        print(
            f"{outcome.grammar.name:<{width}}  {outcome.status:<20}  "
            f"{outcome.executions:>12}  {len(outcome.findings)}"
        )
    failed = [outcome for outcome in outcomes if outcome.status != "ok"]
    for outcome in failed:
        for finding in outcome.findings:
            print(f"{outcome.binary} {finding}  # {outcome.grammar.name}")
        if not outcome.findings:
            print(f"{outcome.grammar.name}: {outcome.status}, see {outcome.log}")
    return not failed


def main() -> None:
    parser = argparse.ArgumentParser(description="Fuzz tree-sitter grammars.")
    parser.add_argument("--manifest-path", type=Path, default=MANIFEST)
    parser.add_argument("--grammar-dir", type=Path, action="append", default=[])
    parser.add_argument("--grammar", action="append", default=[])
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1)
    parser.add_argument("--list", action="store_true")
    args = parser.parse_args()

    packages = direct_dependencies(metadata(args.manifest_path.resolve()))
    runtime = runtime_directory(packages)
    candidates = [
        Path(package["manifest_path"]).parent
        for package in packages
        if package["name"] != RUNTIME_PACKAGE
    ]
    grammars = discover([*candidates, *(path.resolve() for path in args.grammar_dir)])
    if args.grammar:
        unknown = set(args.grammar) - {grammar.name for grammar in grammars}
        if unknown:
            raise SystemExit(f"unknown grammars: {', '.join(sorted(unknown))}")
        grammars = [grammar for grammar in grammars if grammar.name in args.grammar]
    if args.list:
        for grammar in grammars:
            scanner = any(
                (grammar.src / f"scanner.{suffix}").exists() for suffix in ("c", "cc")
            )
            print(
                f"{grammar.name}\tabi {grammar.abi}\t"
                f"{'scanner' if scanner else 'no scanner'}\t{grammar.src}"
            )
        return

    compilers = toolchain()
    try:
        runtime_object = build_runtime(compilers, runtime)
    except subprocess.CalledProcessError as error:
        raise SystemExit(f"building the tree-sitter runtime failed:\n{error.stderr}")
    tracked = tracked_files()
    with ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        outcomes = list(
            pool.map(
                lambda grammar: fuzz(
                    grammar, compilers, runtime, runtime_object, tracked, args.seconds
                ),
                grammars,
            )
        )
    sys.exit(0 if report(outcomes) else 1)


if __name__ == "__main__":
    main()
