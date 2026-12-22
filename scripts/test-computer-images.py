import io
import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from urllib.error import HTTPError

import computer_images as images

WORKFLOWS = images.ROOT / ".github/workflows"
VERSION = "0.3.0-preview.3"
SOURCE = json.loads(images.CATALOG.read_text())
KALI = {
    "id": "dev-kali",
    "ref": "ghcr.io/caudra/computer-dev-kali:latest",
    "arch": ["amd64", "arm64"],
    "preview": True,
    "release": "2026.12",
}
UBUNTU = {"id": "dev-ubuntu", "digest": "sha256:" + "1" * 64}
BASE = images.repository(KALI)


def child(size):
    return json.dumps({"config": {"size": 1}, "layers": [{"size": size}]}).encode()


CHILDREN = {"amd64": child(20), "arm64": child(10)}


def listing(children):
    return json.dumps(
        {
            "manifests": [
                {
                    "digest": images.sha(manifest),
                    "platform": {"os": "linux", "architecture": arch},
                }
                for arch, manifest in children.items()
            ]
        }
    ).encode()


class ComputerImageTests(unittest.TestCase):
    def test_every_released_image_builds_for_linux_and_apple_silicon(self):
        for image in images.released(SOURCE):
            with self.subTest(image=image["id"]):
                self.assertEqual(image["arch"], ["amd64", "arm64"])
                self.assertTrue((images.CONTEXT / image["id"] / "Dockerfile").is_file())
                self.assertRegex(images.fingerprint(image), r"^[\w.]+-[0-9a-f]{12}$")

    def test_a_changed_file_or_version_names_another_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            context = Path(tmp)
            for path in ("dev-kali/Dockerfile", "kali/pins", "desktop/start", "other"):
                file = context / path
                file.parent.mkdir(exist_ok=True)
                file.write_text(path)
            with patch.object(images, "CONTEXT", context):
                seen = [images.fingerprint(KALI)]
                (context / "other").write_text("changed")
                self.assertEqual(images.fingerprint(KALI), seen[0])
                seen.append(images.fingerprint({**KALI, "release": "2027.1"}))
                for path in ("dev-kali/Dockerfile", "kali/pins", "desktop/start"):
                    (context / path).write_text("changed")
                    seen.append(images.fingerprint(KALI))
                (context / "desktop/start").chmod(0o755)
                seen.append(images.fingerprint(KALI))
        self.assertEqual(len(set(seen)), len(seen))

    def test_a_published_build_is_reused_and_a_check_never_pushes(self):
        with (
            patch.object(images, "inspect", return_value=CHILDREN["arm64"]) as inspect,
            patch.object(subprocess, "run") as run,
        ):
            images.build(KALI, "arm64", push=True)
            run.assert_not_called()
            images.build(KALI, "arm64", push=False)
            self.assertIn("--platform=linux/arm64", run.call_args.args[0])
            self.assertNotIn("--push", run.call_args.args[0])
            inspect.return_value = None
            images.build(KALI, "arm64", push=True)
            self.assertIn("--push", run.call_args.args[0])
            with self.assertRaisesRegex(ValueError, "not built for riscv64"):
                images.build(KALI, "riscv64", push=True)

    def test_only_a_missing_image_counts_as_unpublished(self):
        with patch.object(subprocess, "run") as run:
            run.return_value.returncode = 1
            for reason in (b"manifest unknown", b"tag: not found", b"403 Forbidden"):
                run.return_value.stderr = reason
                self.assertIsNone(images.inspect(BASE))
            run.return_value.stderr = b"i/o timeout"
            with self.assertRaisesRegex(ValueError, "i/o timeout"):
                images.inspect(BASE)

    def published(self, tag):
        name = tag.removeprefix(f"{BASE}:{images.fingerprint(KALI)}")
        return CHILDREN[name[1:]] if name else listing(CHILDREN)

    def test_publishing_pins_both_platforms_and_lists_the_image(self):
        catalog = {"images": [dict(UBUNTU), dict(KALI)]}
        digests = {arch: images.sha(value) for arch, value in CHILDREN.items()}
        served = {images.sha(value): json.loads(value) for value in CHILDREN.values()}
        index = images.sha(listing(CHILDREN))
        served[index] = {}
        with (
            patch.object(images, "inspect", side_effect=self.published),
            patch.object(
                images, "public_manifest", side_effect=lambda _, digest: served[digest]
            ) as public,
            patch.object(subprocess, "run") as run,
        ):
            images.publish(catalog, VERSION)
        ubuntu, kali = catalog["images"]
        self.assertEqual(ubuntu, UBUNTU)
        self.assertEqual(kali["digest"], index)
        self.assertEqual(kali["manifests"], digests)
        self.assertEqual(kali["size_bytes"], 21)
        self.assertNotIn("preview", kali)
        self.assertEqual(public.call_count, 3)
        command = run.call_args.args[0]
        for tag in (images.fingerprint(KALI), VERSION, "latest"):
            self.assertIn(f"--tag={BASE}:{tag}", command)
        self.assertEqual(command[-2:], [f"{BASE}@{d}" for d in digests.values()])

    def test_a_missing_or_swapped_platform_stops_the_release(self):
        with (
            patch.object(images, "inspect", return_value=None),
            self.assertRaisesRegex(ValueError, "not built for amd64"),
        ):
            images.index(KALI, VERSION)
        swapped = {**CHILDREN, "arm64": child(99)}
        answers = [*CHILDREN.values(), listing(swapped)]
        with (
            patch.object(images, "inspect", side_effect=answers),
            patch.object(subprocess, "run"),
            self.assertRaisesRegex(ValueError, "differs"),
        ):
            images.index(KALI, VERSION)

    def test_a_private_package_stops_the_release_with_its_fix(self):
        refused = HTTPError("https://ghcr.io/token", 403, "Forbidden", {}, None)  # ty: ignore[invalid-argument-type]
        with (
            patch.object(images, "urlopen", side_effect=refused),
            self.assertRaisesRegex(ValueError, "computer-dev-kali/settings"),
        ):
            images.public_manifest(KALI, images.sha(b"{}"))
        answers = [io.BytesIO(b'{"token": "anonymous"}'), io.BytesIO(b"{}")]
        with (
            patch.object(images, "urlopen", side_effect=answers),
            self.assertRaisesRegex(ValueError, "another manifest"),
        ):
            images.public_manifest(KALI, images.sha(b"[]"))

    def test_release_binaries_embed_the_published_catalog(self):
        text = (WORKFLOWS / "release.yml").read_text()
        jobs = dict(
            zip(
                *[iter(re.split(r"(?m)^  ([a-z][a-z-]*):\n", text)[1:])] * 2,
                strict=True,
            )
        )
        build = jobs["computer-images"]
        ids = re.search(r"image: \[(.+)\]", build)
        self.assertEqual(
            ids and ids[1].split(", "), [i["id"] for i in images.released(SOURCE)]
        )
        self.assertRegex(build, r"arch: arm64\n\s+runner: linux_arm64")
        self.assertIn("--push", build)
        self.assertIn("computer_images.py publish", jobs["computer-catalog"])
        self.assertIn("path: computer-images/catalog.json", jobs["computer-catalog"])
        for job in ("computer-images", "computer-catalog"):
            self.assertIn("packages: write", jobs[job])
        for job in ("build-linux", "build-other"):
            body = jobs[job]
            self.assertIn("computer-catalog]", body)
            embed = body.index(
                "name: computer-catalog\n          path: computer-images\n"
            )
            self.assertLess(body.index("uses: actions/checkout@v7"), embed)
            self.assertLess(embed, body.index("cargo build"))

    def test_the_image_workflow_never_publishes_released_images(self):
        text = (WORKFLOWS / "computer-images.yml").read_text()
        self.assertIn("select(.release | not)", text)
        released = text.split("\n  released:\n")[1]
        self.assertIn("scripts/computer_images.py build", released)
        self.assertNotIn("--push", released)
        self.assertNotIn("packages: write", released)


if __name__ == "__main__":
    unittest.main()
