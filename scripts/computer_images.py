"""Build the computer images a release publishes and pin them in the catalog its binaries embed."""

import argparse
import hashlib
import json
import os
import subprocess
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen

from release import ROOT, require, version

CONTEXT = ROOT / "computer-images"
CATALOG = CONTEXT / "catalog.json"
SHARED = ("desktop", "kali", "upgrade.d")
REGISTRY = "ghcr.io"
PACKAGE_SETTINGS = "https://github.com/orgs/caudra/packages/container/{}/settings"
MEDIA_TYPES = ", ".join(
    f"application/vnd.{kind}"
    for kind in (
        "oci.image.index.v1+json",
        "oci.image.manifest.v1+json",
        "docker.distribution.manifest.list.v2+json",
        "docker.distribution.manifest.v2+json",
    )
)
MISSING = ("manifest unknown", "name unknown", "not found", "403 forbidden", "denied")
IMAGETOOLS = ("docker", "buildx", "imagetools")
HTTP_TIMEOUT = 60


def released(catalog: dict) -> list[dict]:
    return [image for image in catalog["images"] if "release" in image]


def repository(image: dict) -> str:
    return image["ref"].rsplit(":", 1)[0]


def fingerprint(image: dict) -> str:
    """Names what an image is built from, so an unchanged image is published once."""
    stamp = hashlib.sha256()
    for directory in (image["id"], *SHARED):
        for path in sorted((CONTEXT / directory).rglob("*")):
            if path.is_file():
                content = hashlib.sha256(path.read_bytes()).hexdigest()
                mode = "x" if path.stat().st_mode & 0o100 else "-"
                name = path.relative_to(CONTEXT).as_posix()
                stamp.update(f"{name}\0{mode}\0{content}\n".encode())
    return f"{image['release']}-{stamp.hexdigest()[:12]}"


def sha(manifest: bytes) -> str:
    return "sha256:" + hashlib.sha256(manifest).hexdigest()


def inspect(reference: str) -> bytes | None:
    result = subprocess.run(
        [*IMAGETOOLS, "inspect", "--raw", reference], capture_output=True, check=False
    )
    if not result.returncode:
        return result.stdout
    error = result.stderr.decode(errors="replace").strip()
    if any(reason in error.lower() for reason in MISSING):
        return None
    raise ValueError(f"Cannot inspect {reference}: {error}")


def build(image: dict, arch: str, *, push: bool) -> None:
    require(arch in image["arch"], f"{image['id']} is not built for {arch}")
    reference = f"{repository(image)}:{fingerprint(image)}-{arch}"
    if push and inspect(reference):
        print(f"{reference} is already published")
        return
    subprocess.run(
        [
            "docker",
            "buildx",
            "build",
            str(CONTEXT),
            f"--file={CONTEXT / image['id'] / 'Dockerfile'}",
            f"--platform=linux/{arch}",
            "--provenance=false",
            "--pull",
            f"--tag={reference}",
            *(["--push"] if push else []),
        ],
        check=True,
    )


def public_manifest(image: dict, digest: str) -> dict:
    """Fetches a manifest the way a user does, without an account."""
    name = repository(image).removeprefix(f"{REGISTRY}/")
    query = urlencode({"service": REGISTRY, "scope": f"repository:{name}:pull"})
    try:
        with urlopen(
            f"https://{REGISTRY}/token?{query}", timeout=HTTP_TIMEOUT
        ) as response:
            token = json.load(response)["token"]
        request = Request(
            f"https://{REGISTRY}/v2/{name}/manifests/{digest}",
            headers={"Accept": MEDIA_TYPES, "Authorization": f"Bearer {token}"},
        )
        with urlopen(request, timeout=HTTP_TIMEOUT) as response:
            manifest = response.read()
    except HTTPError as error:
        if error.code not in (401, 403, 404):
            raise
        settings = PACKAGE_SETTINGS.format(name.rsplit("/", 1)[1])
        raise ValueError(
            f"{name} cannot be downloaded without an account ({error.code}). "
            f"Make the package public at {settings}, then re-run the failed jobs."
        ) from error
    require(sha(manifest) == digest, f"{name} returned another manifest than {digest}")
    return json.loads(manifest)


def index(image: dict, tag: str) -> tuple[str, dict[str, str]]:
    base, stamp = repository(image), fingerprint(image)
    built = {}
    for arch in image["arch"]:
        manifest = inspect(f"{base}:{stamp}-{arch}")
        if not manifest:
            raise ValueError(f"{image['id']} was not built for {arch}")
        built[arch] = sha(manifest)
    subprocess.run(
        [
            *IMAGETOOLS,
            "create",
            *(f"--tag={base}:{name}" for name in (stamp, tag, "latest")),
            *(f"{base}@{digest}" for digest in built.values()),
        ],
        check=True,
    )
    manifest = inspect(f"{base}:{stamp}")
    if not manifest:
        raise ValueError(f"{base}:{stamp} was not published")
    listed = {
        entry["platform"]["architecture"]: entry["digest"]
        for entry in json.loads(manifest)["manifests"]
    }
    require(listed == built, f"{base}:{stamp} differs from the images built for it")
    return sha(manifest), built


def download_size(manifest: dict) -> int:
    return manifest["config"]["size"] + sum(
        layer["size"] for layer in manifest["layers"]
    )


def publish(catalog: dict, tag: str) -> None:
    for image in released(catalog):
        digest, manifests = index(image, tag)
        public_manifest(image, digest)
        image["digest"] = digest
        image["manifests"] = manifests
        image["size_bytes"] = max(
            download_size(public_manifest(image, child)) for child in manifests.values()
        )
        image.pop("preview", None)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    builder = commands.add_parser("build")
    builder.add_argument("--image", required=True)
    builder.add_argument("--arch", required=True)
    builder.add_argument("--push", action="store_true")
    commands.add_parser("publish")
    args = parser.parse_args()
    catalog = json.loads(CATALOG.read_text())
    if args.command == "build":
        image = next((i for i in released(catalog) if i["id"] == args.image), None)
        if not image:
            parser.error(f"{args.image} is not an image a release publishes")
        build(image, args.arch, push=args.push)
        return
    tag = os.environ["GITHUB_REF_NAME"]
    version(tag)
    publish(catalog, tag[1:])
    CATALOG.write_text(json.dumps(catalog, indent=2) + "\n")
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
        for image in released(catalog):
            print(f"- `{repository(image)}@{image['digest']}`", file=summary)
            for arch, digest in image["manifests"].items():
                print(f"  - `linux/{arch}`: `{digest}`", file=summary)


if __name__ == "__main__":
    main()
