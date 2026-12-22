import json
import os
import re
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

from relay_inputs import fingerprint
from release import (
    REPOSITORY,
    ROOT,
    SHA,
    assert_tag_commit,
    digest,
    precedence,
    releases,
    require,
    version,
)

IMAGE = f"ghcr.io/{REPOSITORY}-relay"
DOCKERFILE = ROOT / "caudra-relay/Dockerfile"
PLATFORM = "linux/amd64"
BINARY = "/usr/local/bin/caudra-relay"
BUILD = (
    "docker",
    "buildx",
    "build",
    "--file",
    str(DOCKERFILE),
    "--platform",
    PLATFORM,
    "--provenance=false",
    "--pull",
)
INSPECT = ("docker", "buildx", "imagetools", "inspect")
VERSION = "org.opencontainers.image.version"
REVISION = "org.opencontainers.image.revision"
INPUTS = "ai.caudra.relay.inputs"
BINARY_VERSION = "ai.caudra.relay.binary.version"
BINARY_REVISION = "ai.caudra.relay.binary.revision"
CHECKSUM = "ai.caudra.relay.binary.sha256"
HASH = re.compile(r"[0-9a-f]{64}")


@dataclass(frozen=True)
class Binary:
    tag: str
    revision: str
    checksum: str


def output(*args: str) -> str:
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def resolve(image: str) -> str | None:
    result = subprocess.run(
        [*INSPECT, "--format", "{{json .Manifest}}", image],
        capture_output=True,
        check=False,
        text=True,
    )
    if result.returncode:
        if (
            "manifest unknown" in result.stderr.lower()
            or result.stderr.strip().endswith(": not found")
        ):
            return None
        raise ValueError(f"Cannot resolve {image}: {result.stderr.strip()}")
    descriptor = json.loads(result.stdout)
    if "manifests" in descriptor:
        candidates = [
            m
            for m in descriptor["manifests"]
            if m.get("platform", {}).get("os") == "linux"
            and m["platform"].get("architecture") == "amd64"
        ]
        require(len(candidates) == 1, f"Expected one {PLATFORM} manifest for {image}")
        descriptor = candidates[0]
    sha = descriptor["digest"]
    require(
        re.fullmatch(r"sha256:[0-9a-f]{64}", sha) is not None,
        f"Invalid digest for {image}",
    )
    return f"{image.rsplit(':', 1)[0]}@{sha}"


def builder_image() -> str:
    base = next(
        line.removeprefix("ARG BUILDER=")
        for line in DOCKERFILE.read_text().splitlines()
        if line.startswith("ARG BUILDER=")
    )
    builder = resolve(base)
    if not builder:
        raise ValueError(f"Missing relay builder {base}")
    return builder


def prior_releases(tag: str, published: list[dict]) -> dict[str, str]:
    preview = version(tag)[1] is not None
    return {
        item["tag_name"]: item["target_commitish"]
        for item in published
        if not item["draft"]
        and item["prerelease"] == preview
        and (version(item["tag_name"])[1] is not None) == preview
        and precedence(item["tag_name"]) < precedence(tag)
    }


def verify(image: str, tag: str, revision: str) -> None:
    require(SHA.fullmatch(revision) is not None, f"Invalid source commit on {tag}")
    assert_tag_commit(tag, revision)
    subprocess.run(
        [
            "cosign",
            "verify",
            "--certificate-identity",
            f"https://github.com/{REPOSITORY}/.github/workflows/release.yml@refs/tags/{tag}",
            "--certificate-oidc-issuer",
            "https://token.actions.githubusercontent.com",
            "--certificate-github-workflow-sha",
            revision,
            image,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )


def reusable(
    labels: dict, prior: dict[str, str], tag: str, stamp: str
) -> tuple[Binary | None, str]:
    if not any(k.startswith("ai.caudra.relay.") for k in labels):
        return None, "previous image predates binary fingerprints"
    require(
        {VERSION, REVISION, INPUTS, BINARY_VERSION, BINARY_REVISION, CHECKSUM}
        <= labels.keys(),
        "Incomplete relay provenance",
    )
    require(
        labels[VERSION] == tag[1:] and labels[REVISION] == prior[tag],
        "Previous image does not match its release",
    )
    binary = Binary(
        "v" + labels[BINARY_VERSION], labels[BINARY_REVISION], labels[CHECKSUM]
    )
    require(
        binary.tag in prior
        and prior[binary.tag] == binary.revision
        and SHA.fullmatch(binary.revision) is not None,
        "Unknown relay binary origin",
    )
    require(
        HASH.fullmatch(binary.checksum) is not None
        and HASH.fullmatch(labels[INPUTS]) is not None,
        "Invalid relay hash",
    )
    if labels[INPUTS] != stamp:
        return None, "binary inputs changed"
    return binary, f"reused from {tag}"


def extract(image: str, path: Path, checksum: str) -> None:
    container = output("docker", "create", image)
    try:
        subprocess.run(["docker", "cp", f"{container}:{BINARY}", path], check=True)
    finally:
        subprocess.run(["docker", "rm", container], check=True)
    require(
        not path.is_symlink() and path.is_file() and digest(path) == checksum,
        "Relay binary digest mismatch",
    )


def previous(tag: str, stamp: str, path: Path) -> tuple[Binary | None, str]:
    if os.environ.get("CAUDRA_RELAY_FORCE_REBUILD") == tag:
        return None, "forced rebuild"
    prior = prior_releases(tag, releases())
    if not prior:
        return None, "first release in this channel"
    last = max(prior, key=precedence)
    image = resolve(f"{IMAGE}:{last[1:]}")
    if not image:
        return None, "no previous image"
    verify(image, last, prior[last])
    subprocess.run(["docker", "pull", image], check=True)
    config = output(
        "docker", "image", "inspect", "--format", "{{json .Config.Labels}}", image
    )
    labels = json.loads(config) or {}
    binary, reason = reusable(labels, prior, last, stamp)
    if binary:
        if binary.tag != last:
            assert_tag_commit(binary.tag, binary.revision)
        extract(image, path, binary.checksum)
    return binary, reason


def compile_relay(builder: str, directory: Path) -> None:
    subprocess.run(
        [
            *BUILD,
            "--build-arg",
            f"BUILDER={builder}",
            "--target",
            "relay-binary",
            "--output",
            f"type=local,dest={directory}",
            ".",
        ],
        cwd=ROOT,
        check=True,
    )


def package(
    tag: str, revision: str, stamp: str, binary: Binary, directory: Path
) -> str:
    image = f"{IMAGE}:{tag[1:]}"
    labels = {
        VERSION: tag[1:],
        REVISION: revision,
        INPUTS: stamp,
        BINARY_VERSION: binary.tag[1:],
        BINARY_REVISION: binary.revision,
        CHECKSUM: binary.checksum,
    }
    subprocess.run(
        [
            *BUILD,
            "--no-cache-filter",
            "runtime",
            "--build-context",
            f"relay-binary={directory}",
            *(f"--label={key}={value}" for key, value in labels.items()),
            "--tag",
            image,
            "--load",
            str(directory),
        ],
        cwd=ROOT,
        check=True,
    )
    run = ("docker", "run", "--rm", "--network=none")
    require(
        output(*run, "--entrypoint", "sha256sum", image, BINARY).split()[0]
        == binary.checksum,
        "Packaged relay digest mismatch",
    )
    require(
        output(*run, image, "--version") == f"caudra-relay {binary.tag[1:]}",
        "Packaged relay version mismatch",
    )
    return image


def publish(image: str) -> str:
    expected = output("docker", "image", "inspect", "--format", "{{.Id}}", image)
    subprocess.run(["docker", "push", "--platform", PLATFORM, image], check=True)
    pinned = resolve(image)
    if (
        not pinned
        or json.loads(output(*INSPECT, "--raw", pinned))["config"]["digest"] != expected
    ):
        raise ValueError("Published relay differs from the tested image")
    subprocess.run(["cosign", "sign", "--yes", pinned], check=True)
    return pinned


def main() -> None:
    tag, revision = os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_SHA"]
    version(tag)
    assert_tag_commit(tag, revision)
    builder = builder_image()
    stamp = fingerprint(builder)
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "caudra-relay"
        binary, reason = previous(tag, stamp, path)
        if not binary:
            compile_relay(builder, path.parent)
            binary = Binary(tag, revision, digest(path))
        image = package(tag, revision, stamp, binary, path.parent)
    assert_tag_commit(tag, revision)
    reference = publish(image)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
        print(f"Relay image `{tag}` at `{revision}`: `{reference}`", file=summary)
        print(
            f"\nBinary `{binary.tag}` at `{binary.revision}` ({reason}), SHA-256 `{binary.checksum}`",
            file=summary,
        )


if __name__ == "__main__":
    main()
