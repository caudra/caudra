import json
import os
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import call, patch

import relay_release as relay

FIRST = "v0.3.0-preview.2"
LAST = "v0.3.0-preview.10"
NEXT = "v0.3.0-preview.11"
COMMITS = {FIRST: "a" * 40, LAST: "b" * 40}
STAMP = "1" * 64
CHECKSUM = "2" * 64
DIGEST = "sha256:" + "3" * 64
PINNED = f"{relay.IMAGE}@{DIGEST}"
LABELS = {
    relay.VERSION: LAST[1:],
    relay.REVISION: COMMITS[LAST],
    relay.INPUTS: STAMP,
    relay.BINARY_VERSION: FIRST[1:],
    relay.BINARY_REVISION: COMMITS[FIRST],
    relay.CHECKSUM: CHECKSUM,
}


def published(tag, *, draft=False):
    return {
        "tag_name": tag,
        "prerelease": "-" in tag,
        "draft": draft,
        "target_commitish": COMMITS.get(tag, "c" * 40),
    }


class RelayReleaseTests(unittest.TestCase):
    @unittest.skipUnless(
        os.environ.get("CAUDRA_RELAY_SMOKE") == "1", "requires BuildKit"
    )
    def test_build_and_repackage_without_publishing(self):
        version = tomllib.loads((relay.ROOT / "Cargo.toml").read_text())["workspace"][
            "package"
        ]["version"]
        tag = f"v{version}"
        builder = relay.builder_image()
        stamp = relay.fingerprint(builder)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "caudra-relay"
            relay.compile_relay(builder, path.parent)
            binary = relay.Binary(tag, COMMITS[FIRST], relay.digest(path))
            first = relay.package(tag, binary.revision, stamp, binary, path.parent)
            path.unlink()
            relay.extract(first, path, binary.checksum)
            relay.package(f"{tag}-trial", COMMITS[LAST], stamp, binary, path.parent)
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                relay.extract(first, path, CHECKSUM)

    def test_selects_previous_published_release_in_channel(self):
        releases = [
            published(tag) for tag in [LAST, "v0.2.0", NEXT, FIRST, "v0.3.1-preview.1"]
        ]
        releases.append(published("v0.3.0-preview.10.1", draft=True))
        self.assertEqual(relay.prior_releases(NEXT, releases), COMMITS)
        self.assertEqual(relay.prior_releases("v0.3.0", releases), {"v0.2.0": "c" * 40})

    def test_compile_when_forced_missing_or_legacy(self):
        with (
            patch.dict(os.environ, CAUDRA_RELAY_FORCE_REBUILD=NEXT),
            patch.object(relay, "releases") as history,
        ):
            self.assertIsNone(relay.previous(NEXT, STAMP, Path())[0])
            history.assert_not_called()
        with (
            patch.dict(os.environ, CAUDRA_RELAY_FORCE_REBUILD=FIRST),
            patch.object(relay, "releases", return_value=[published(LAST)]),
            patch.object(relay, "resolve", return_value=None) as lookup,
        ):
            self.assertIsNone(relay.previous(FIRST, STAMP, Path())[0])
            lookup.assert_not_called()
            self.assertIsNone(relay.previous(NEXT, STAMP, Path())[0])
            lookup.assert_called_once_with(f"{relay.IMAGE}:{LAST[1:]}")
        self.assertIsNone(relay.reusable({}, COMMITS, LAST, STAMP)[0])
        self.assertIsNone(relay.reusable(LABELS, COMMITS, LAST, "4" * 64)[0])

    def test_missing_or_inconsistent_provenance_stops_reuse(self):
        for key, value in [
            (relay.CHECKSUM, "bad"),
            (relay.BINARY_VERSION, "0.2.0"),
            (relay.BINARY_REVISION, COMMITS[LAST]),
            (relay.VERSION, NEXT[1:]),
            (relay.REVISION, COMMITS[FIRST]),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                relay.reusable({**LABELS, key: value}, COMMITS, LAST, STAMP)
        with self.assertRaisesRegex(ValueError, "Incomplete"):
            relay.reusable({relay.INPUTS: STAMP}, COMMITS, LAST, STAMP)

    def test_resolves_only_the_target_platform(self):
        def manifest(arch):
            return {
                "platform": {"os": "linux", "architecture": arch},
                "digest": DIGEST if arch == "amd64" else "sha256:" + "f" * 64,
            }

        with patch.object(subprocess, "run") as run:
            run.return_value.returncode = 0
            run.return_value.stdout = json.dumps(
                {"manifests": [manifest("arm64"), manifest("amd64")]}
            )
            self.assertEqual(relay.resolve("rust:tag"), f"rust@{DIGEST}")
            run.return_value.stdout = json.dumps({"digest": DIGEST})
            self.assertEqual(relay.resolve(f"{relay.IMAGE}:tag"), PINNED)
            run.return_value.stdout = json.dumps({"manifests": [manifest("arm64")]})
            with self.assertRaises(ValueError):
                relay.resolve("rust:tag")
            run.return_value.returncode = 1
            run.return_value.stderr = "manifest unknown"
            self.assertIsNone(relay.resolve("test:tag"))
            run.return_value.stderr = "authentication failed"
            with self.assertRaises(ValueError):
                relay.resolve("test:tag")

    def test_verified_chain_uses_one_pinned_image_and_original_version(self):
        path = Path("caudra-relay")
        with (
            patch.dict(os.environ, CAUDRA_RELAY_FORCE_REBUILD=""),
            patch.object(
                relay, "releases", return_value=[published(tag) for tag in COMMITS]
            ),
            patch.object(relay, "resolve", return_value=PINNED) as resolve,
            patch.object(relay, "assert_tag_commit") as check,
            patch.object(relay, "output", return_value=json.dumps(LABELS)),
            patch.object(relay, "extract") as extract,
            patch.object(subprocess, "run") as run,
        ):
            binary, _ = relay.previous(NEXT, STAMP, path)
            self.assertEqual(binary, relay.Binary(FIRST, COMMITS[FIRST], CHECKSUM))
            resolve.assert_called_once_with(f"{relay.IMAGE}:{LAST[1:]}")
            self.assertEqual(
                check.call_args_list,
                [call(LAST, COMMITS[LAST]), call(FIRST, COMMITS[FIRST])],
            )
            verify, pull = run.call_args_list
            args = verify.args[0]
            self.assertEqual(args[:2], ["cosign", "verify"])
            self.assertEqual(
                args[args.index("--certificate-identity") + 1],
                f"https://github.com/caudra/caudra/.github/workflows/release.yml@refs/tags/{LAST}",
            )
            self.assertEqual(
                args[args.index("--certificate-github-workflow-sha") + 1], COMMITS[LAST]
            )
            self.assertEqual(args[-1], PINNED)
            self.assertEqual(pull.args[0], ["docker", "pull", PINNED])
            extract.assert_called_once_with(PINNED, path, CHECKSUM)
            extract.reset_mock()
            run.side_effect = subprocess.CalledProcessError(1, "cosign")
            with self.assertRaises(subprocess.CalledProcessError):
                relay.previous(NEXT, STAMP, path)
            extract.assert_not_called()

    def test_tampering_removes_container_and_refuses_binary(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(relay, "output", return_value="container"),
            patch.object(subprocess, "run") as run,
        ):
            path = Path(tmp) / "binary"
            path.write_bytes(b"corrupt")
            with self.assertRaisesRegex(ValueError, "digest mismatch"):
                relay.extract(PINNED, path, CHECKSUM)
            run.assert_called_with(["docker", "rm", "container"], check=True)

    def test_refreshes_runtime_and_checks_both_identity_and_digest(self):
        binary = relay.Binary(FIRST, COMMITS[FIRST], CHECKSUM)
        with (
            patch.object(subprocess, "run") as run,
            patch.object(
                relay,
                "output",
                side_effect=[
                    CHECKSUM,
                    f"caudra-relay {FIRST[1:]}",
                    CHECKSUM,
                    "wrong",
                    STAMP,
                ],
            ),
        ):
            image = relay.package(LAST, COMMITS[LAST], STAMP, binary, Path("artifacts"))
            self.assertEqual(image, f"{relay.IMAGE}:{LAST[1:]}")
            command = run.call_args.args[0]
            self.assertIn("--pull", command)
            self.assertEqual(command[command.index("--no-cache-filter") + 1], "runtime")
            self.assertIn("relay-binary=artifacts", command)
            for k, v in LABELS.items():
                self.assertIn(f"--label={k}={v}", command)
            for mismatch in ("version", "digest"):
                with self.assertRaisesRegex(ValueError, f"{mismatch} mismatch"):
                    relay.package(LAST, COMMITS[LAST], STAMP, binary, Path("artifacts"))

    def test_signs_only_the_tested_platform_digest(self):
        with (
            patch.object(relay, "resolve", return_value=PINNED),
            patch.object(
                relay,
                "output",
                side_effect=[DIGEST, json.dumps({"config": {"digest": DIGEST}})],
            ) as inspect,
            patch.object(subprocess, "run") as run,
        ):
            self.assertEqual(relay.publish("test:tag"), PINNED)
            inspect.assert_called_with(*relay.INSPECT, "--raw", PINNED)
            run.assert_called_with(["cosign", "sign", "--yes", PINNED], check=True)

    def test_never_sign_a_swapped_manifest(self):
        with (
            patch.object(relay, "resolve", return_value=PINNED),
            patch.object(
                relay,
                "output",
                side_effect=[DIGEST, json.dumps({"config": {"digest": "another"}})],
            ),
            patch.object(subprocess, "run") as run,
        ):
            with self.assertRaisesRegex(ValueError, "differs"):
                relay.publish("test:tag")
            self.assertEqual(run.call_count, 1)

    def test_publication_requires_the_signed_relay(self):
        text = (relay.ROOT / ".github/workflows/release.yml").read_text()
        publish, image = text.split("\n  publish:\n")[1].split("\n  relay-image:\n")
        self.assertIn(
            "needs: [validate, build-linux, build-other, android, sign-android, relay-image]",
            publish,
        )
        self.assertIn("python3 scripts/relay_release.py", image)
        self.assertIn("vars.CAUDRA_RELAY_FORCE_REBUILD", image)
        self.assertIn("id-token: write", image)
        self.assertIn("packages: write", image)
        recipe = relay.DOCKERFILE.read_text().split(" AS runtime\n")[1]
        self.assertIn("apt-get update --error-on=any", recipe)
        self.assertIn("apt-get upgrade", recipe)
        self.assertIn("COPY --from=relay-binary", recipe)


if __name__ == "__main__":
    unittest.main()
