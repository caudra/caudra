#!/usr/bin/env python3

import copy
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import tarfile
import tempfile
import textwrap
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

import android_release as ANDROID

SPEC = importlib.util.spec_from_file_location(
    "release", Path(__file__).with_name("release.py")
)
if SPEC is None or SPEC.loader is None:
    raise ImportError("Cannot load release.py")
RELEASE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RELEASE)

TAG = "v0.2.0-preview.1"
APK = "caudra-android-preview.apk"
APK_BYTES = b"verified preview"
APK_DIGEST = hashlib.sha256(APK_BYTES).hexdigest()
COMMIT = "a" * 40
OTHER_COMMIT = "b" * 40
TITLE = "Caudra 0.2 Preview 1"
COMPACT_POLICY = "<!-- caudra-attribution-layout: compact -->"
DRAFT = {
    "id": 123,
    "tag_name": TAG,
    "target_commitish": COMMIT,
    "draft": True,
    "immutable": False,
    "prerelease": True,
    "assets": [],
    "body": COMPACT_POLICY,
}
PUBLISHED_ERROR = "Published releases must never be modified"
INVENTORY_ERROR = "Asset inventory mismatch"
UPLOAD_ERROR = "simulated interrupted upload"
WORKFLOWS = Path(__file__).resolve().parent.parent / ".github/workflows"
SMOKE_STARTUP_ERROR = "resolve data directory: Permission denied"
CURATED_NOTES = (
    "- One highlight.\n\n### Changes\n\n- **Version-specific.** User-facing changes.\n"
)
GENERATED_NEW_USERS = "### New to Caudra?"
GENERATED_FIRST_UPDATE = "### Updating\n"
PREVIEW_CHANNEL = "caudra update --channel preview"
STABLE_CHANNEL = "caudra update --channel stable"
LEAD_ERROR = "highlights"
GENERATED_ERROR = "generated section"
PAGE_HEADING_ERROR = "### headings"
JS_GUEST_ACTION = WORKFLOWS.parent / "actions/js-guest/action.yml"
JS_GUEST_USE = "uses: ./.github/actions/js-guest"
SYNTAX_GUEST_ACTION = WORKFLOWS.parent / "actions/syntax-guest/action.yml"
SYNTAX_GUEST_USE = "uses: ./.github/actions/syntax-guest"
GUEST_USES = (JS_GUEST_USE, SYNTAX_GUEST_USE)
GUEST_FETCH = "cargo fetch --locked --manifest-path workcell/crates/js-guest/Cargo.toml"
SYNTAX_GUEST_FETCH = (
    "cargo fetch --locked --manifest-path workcell/crates/syntax-guest/Cargo.toml"
)
CACHE_ACTION_VERSION = "v6.1.0"
ALPINE_CACHE_PATHS = (
    "${{ runner.temp }}/alpine-cargo/registry/cache",
    "${{ runner.temp }}/alpine-cargo/git/db",
)
SMOKE_DIRECTORIES = (
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="release test ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        root_patch = patch.object(RELEASE, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)
        notes = self.root / "release-notes"
        notes.mkdir()
        for tag in (TAG, "v0.2.0"):
            (notes / f"{tag[1:]}.md").write_text(CURATED_NOTES, encoding="utf-8")
        (self.root / "Cargo.toml").write_text(
            '[package]\nname = "caudra"\nversion.workspace = true\n'
            '[workspace]\nmembers = ["workcell/crates/workcell", "workcell/crates/tool-contract"]\n'
            'exclude = ["vendor/example"]\n'
            f'[workspace.package]\nversion = "{TAG[1:]}"\n'
        )
        for member, name in (
            ("workcell/crates/workcell", "workcell"),
            ("workcell/crates/tool-contract", "workcell-tool-contract"),
            ("vendor/example", "example"),
        ):
            directory = self.root / member
            directory.mkdir(parents=True)
            version = (
                'version = "1.0.0"' if name == "example" else "version.workspace = true"
            )
            (directory / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\n{version}\n'
            )
        for name in RELEASE.INSTALLERS:
            (self.root / name).write_bytes(f"installer source: {name}\n".encode())
        self.artifacts = self.root / "artifacts"
        self.artifacts.mkdir()
        self.remote = copy.deepcopy(DRAFT)
        self.uploaded = {}
        self.publications = []
        self.upload_calls = []
        self.corrupt_download = False
        self.publish_after_upload = False
        self.fail_upload = None

    @staticmethod
    def file_records(files):
        return [
            {
                "path": name,
                "sha256": hashlib.sha256(data).hexdigest(),
                "size": len(data),
            }
            for name, data in sorted(files.items())
        ]

    @staticmethod
    def tar_bytes(files):
        output = io.BytesIO()
        with tarfile.open(fileobj=output, mode="w:gz") as archive:
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                archive.addfile(member, io.BytesIO(data))
        return output.getvalue()

    def attribution_files(self, target, layout="compact"):
        evidence = {
            "LICENSE": b"license text\n",
            "NOTICE": b"copyright notice\n",
            "ATTRIBUTION.txt": b"inventory\n",
            "policy.json": b"{}\n",
            "graphs/artifact/Cargo.lock": b"version = 4\n",
            "graphs/guest/Cargo.lock": b"version = 4\n",
            "graphs/syntax-guest/Cargo.lock": b"version = 4\n",
            "graphs/web-ui/bun.lock": b"{}\n",
            "rust-runtime/COPYRIGHT-library.html": b"runtime legal report\n",
        }
        graphs = [
            {
                "name": name,
                "package": package,
                "version": version,
                "default_features": default_features,
                "lockfile": f"graphs/{name}/{lockfile}",
                "packages": ["fixture"],
            }
            for name, package, version, default_features, lockfile in (
                ("artifact", "caudra", TAG[1:], True, "Cargo.lock"),
                ("guest", "workcell-js-guest", "0.1.0", True, "Cargo.lock"),
                ("syntax-guest", "workcell-syntax-guest", "0.1.0", True, "Cargo.lock"),
                ("web-ui", "caudra-serve-web", "0.0.0", False, "bun.lock"),
            )
        ]
        evidence["manifest.json"] = json.dumps(
            {
                "schema_version": 1,
                "target": target,
                "files": self.file_records(evidence),
                "graphs": graphs,
                "packages": [
                    {
                        "id": "fixture",
                        "notices": ["LICENSE"],
                        "selected_license": ["MIT"],
                    }
                ],
                "rust_runtime": [
                    {
                        "graphs": ["artifact", "guest", "syntax-guest"],
                        "report": "rust-runtime/COPYRIGHT-library.html",
                        "files": [{"path": "rust-runtime/COPYRIGHT-library.html"}],
                    }
                ],
            }
        ).encode()
        if layout == "expanded":
            return evidence
        files = {
            "LICENSE": evidence["LICENSE"],
            "NOTICE": evidence["NOTICE"],
            "THIRD_PARTY_NOTICES.txt": b"dependency license text\n",
            "ATTRIBUTION.txt": RELEASE.COMPACT_MARKER + b"See attribution.tar.gz\n",
            "attribution.tar.gz": self.tar_bytes(evidence),
        }
        files["manifest.json"] = json.dumps(
            {
                "schema_version": 2,
                "layout": "compact",
                "target": target,
                "files": self.file_records(files),
                "graphs": [
                    {key: graph[key] for key in RELEASE.GRAPH_IDENTITY}
                    for graph in graphs
                ],
                "evidence_manifest": {
                    "archive": "attribution.tar.gz",
                    "member": "manifest.json",
                    "sha256": hashlib.sha256(evidence["manifest.json"]).hexdigest(),
                    "size": len(evidence["manifest.json"]),
                },
            }
        ).encode()
        return files

    def seed_archives(self, layout="compact"):
        (self.artifacts / APK).write_bytes(APK_BYTES)
        for target in RELEASE.TARGETS:
            files = {
                f"licenses/{name}": data
                for name, data in self.attribution_files(target, layout).items()
            }
            for name in RELEASE.asset_names(TAG):
                if target not in name:
                    continue
                path = self.artifacts / name
                payload = {
                    **files,
                    "caudra.exe"
                    if target.endswith("windows-msvc")
                    else "caudra": b"binary fixture",
                }
                if name.endswith(".zip"):
                    with zipfile.ZipFile(path, "w") as archive:
                        for member, data in payload.items():
                            archive.writestr(member, data)
                else:
                    path.write_bytes(self.tar_bytes(payload))

    def fake_api(self, path, payload=None):
        if path.startswith("git/ref/tags/"):
            return {"object": {"type": "commit", "sha": COMMIT}}
        self.assertEqual(path, f"releases/{DRAFT['id']}")
        if payload is not None:
            self.publications.append(payload)
            self.remote.update(payload)
        return copy.deepcopy(self.remote)

    def fake_gh(self, *arguments):
        self.assertEqual(arguments[0], "release")
        if arguments[1] == "upload":
            source = Path(arguments[3])
            self.upload_calls.append(source.name)
            if source.name == self.fail_upload:
                raise RuntimeError(UPLOAD_ERROR)
            self.uploaded[source.name] = source.read_bytes()
            self.remote["assets"] = [
                {"name": name, "size": len(data), "state": "uploaded"}
                for name, data in self.uploaded.items()
            ]
            if self.publish_after_upload:
                self.remote["draft"] = False
        elif arguments[1] == "download":
            directory = Path(arguments[-1])
            for name, data in self.uploaded.items():
                (directory / name).write_bytes(data)
            if self.corrupt_download:
                (directory / "install.sh").write_bytes(b"corrupted installer")
        else:
            self.fail(f"Unexpected release operation: {arguments}")
        return ""

    def publish(self, layout="compact", published=(), previous="none", shipping=TAG):
        with (
            patch.dict(
                os.environ,
                ANDROID_SHA256=APK_DIGEST,
                ANDROID_PREVIOUS=previous,
                ANDROID_VERSION=shipping[1:],
            ),
            patch.object(RELEASE, "ROOT", self.root),
            patch.object(RELEASE, "api", side_effect=self.fake_api),
            patch.object(
                RELEASE, "releases", side_effect=lambda: [self.remote, *published]
            ),
            patch.object(RELEASE, "gh", side_effect=self.fake_gh),
        ):
            RELEASE.publish(TAG, COMMIT, self.artifacts, layout)

    def test_strict_semver(self):
        valid = (
            TAG,
            "v0.0.0",
            "v1.2.3",
            "v1.2.3-0",
            "v1.2.3-rc.10+build.001",
            "v1.2.3-alpha-beta.01a",
        )
        for tag in valid:
            with self.subTest(tag=tag):
                RELEASE.version(tag)
        invalid = (
            "0.2.0-preview.1",
            "V0.2.0",
            "v01.2.3",
            "v1.02.3",
            "v1.2.03",
            "v1.2",
            "v1.2.3.4",
            "v1.2.3-preview.01",
            "v1.2.3-01",
            "v1.2.3-",
            "v1.2.3+",
            "v1.2.3-a..b",
            "v1.2.3-α",
            "v1.2.3\n",
            "v1.2.3/other",
        )
        for tag in invalid:
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                RELEASE.version(tag)

    def test_title_and_prerelease_classification(self):
        self.assertEqual(RELEASE.release_title(TAG), TITLE)
        self.assertEqual(RELEASE.release_title("v0.2.1"), "Caudra 0.2.1")
        self.assertEqual(
            RELEASE.release_title("v0.2.1-preview.2"), "Caudra 0.2.1 Preview 2"
        )
        self.assertIsNone(RELEASE.version("v0.2.0+build.1")[1])
        self.assertEqual(RELEASE.version("v0.2.0-rc.1")[1], "rc.1")

    def test_release_notes_leave_title_and_source_to_release_metadata(self):
        notes = RELEASE.release_notes(TAG)
        for expected in (
            "Preview / prerelease.",
            CURATED_NOTES.strip(),
            COMPACT_POLICY,
        ):
            with self.subTest(expected=expected):
                self.assertIn(expected, notes)
        for metadata in (TITLE, TAG, "github.com/caudra/caudra/commit/"):
            with self.subTest(metadata=metadata):
                self.assertNotIn(metadata, notes)
        self.assertEqual(notes, RELEASE.release_notes(TAG))

    def test_stable_release_notes_do_not_claim_preview_status(self):
        notes = RELEASE.release_notes("v0.2.0")
        self.assertIn("Stable release.", notes)
        self.assertNotIn("Preview / prerelease", notes)

    def test_notes_must_exist_for_the_exact_version_and_be_reviewed(self):
        path = self.root / "release-notes" / f"{TAG[1:]}.md"
        for content in (
            "",
            "  \n",
            "TODO: write changes",
            "{{ highlights }}",
            COMPACT_POLICY,
        ):
            with self.subTest(content=content), self.assertRaises(ValueError):
                path.write_text(content)
                RELEASE.release_notes(TAG)
        path.unlink()
        with self.assertRaisesRegex(ValueError, "Missing version-specific"):
            RELEASE.release_notes(TAG)
        path.symlink_to(self.root / "release-notes" / "0.2.0.md")
        with self.assertRaisesRegex(ValueError, "Missing version-specific"):
            RELEASE.release_notes(TAG)

    def test_release_notes_add_install_and_update_steps(self):
        first = RELEASE.release_notes(TAG)
        for expected in (GENERATED_NEW_USERS, GENERATED_FIRST_UPDATE, PREVIEW_CHANNEL):
            with self.subTest(expected=expected):
                self.assertIn(expected, first)
        self.assertLess(
            first.index(CURATED_NOTES.strip()), first.index(GENERATED_NEW_USERS)
        )

        stable = RELEASE.release_notes("v0.2.0")
        self.assertIn("### Updating from 0.2 Preview 1\n", stable)
        self.assertIn(STABLE_CHANNEL, stable)
        self.assertNotIn(PREVIEW_CHANNEL, stable)

    def test_update_steps_name_the_previous_release_by_precedence(self):
        notes = self.root / "release-notes"
        for name in ("0.2.0-preview.9", "0.2.0-preview.10", "0.1.9", "0.3.0", "draft"):
            (notes / f"{name}.md").write_text(CURATED_NOTES, encoding="utf-8")
        self.assertEqual(RELEASE.previous_release("v0.2.0"), "v0.2.0-preview.10")
        self.assertEqual(
            RELEASE.previous_release("v0.2.0-preview.10"), "v0.2.0-preview.9"
        )
        self.assertEqual(RELEASE.previous_release("v0.2.0-preview.1"), "v0.1.9")
        self.assertIn(
            "### Updating from 0.2 Preview 10\n", RELEASE.release_notes("v0.2.0")
        )
        self.assertLess(
            RELEASE.precedence("v0.2.0-rc.1"), RELEASE.precedence("v0.2.0-rc.beta")
        )
        self.assertLess(
            RELEASE.precedence("v0.2.0-rc"), RELEASE.precedence("v0.2.0-rc.1")
        )

    def test_notes_hold_only_what_changed(self):
        path = self.root / "release-notes" / f"{TAG[1:]}.md"
        lead = "- A change.\n\n"
        for content, error in (
            ("### Highlights\n\n- **A.** B.\n", LEAD_ERROR),
            ("> [!IMPORTANT]\n> Restart.\n", LEAD_ERROR),
            ("A summary.\n\n### Changes\n\n- **A.** B.\n", LEAD_ERROR),
            ("* A change.\n", LEAD_ERROR),
            (f"{lead}### New to Caudra?\n\nRead on.\n", GENERATED_ERROR),
            (f"{lead}### Updating from Preview 1\n\nRun it.\n", GENERATED_ERROR),
            (f"{lead}## Updating\n\nRun it.\n", GENERATED_ERROR),
            (f"{lead}## Highlights\n\n- **A.** B.\n", PAGE_HEADING_ERROR),
            (f"{lead}# Caudra\n", PAGE_HEADING_ERROR),
        ):
            with (
                self.subTest(content=content),
                self.assertRaisesRegex(ValueError, error),
            ):
                path.write_text(content, encoding="utf-8")
                RELEASE.release_notes(TAG)
        fenced = f"{lead}### Shell\n\n```sh\n# Updating the PATH\n## comment\n```\n"
        path.write_text(fenced, encoding="utf-8")
        self.assertIn("# Updating the PATH", RELEASE.release_notes(TAG))

    def test_attribution_variable_has_a_compact_default_and_strict_values(self):
        for value in ("", "false", "0", " FALSE ", "\t0\n"):
            with self.subTest(value=value):
                self.assertEqual(RELEASE.attribution_layout(value), "compact")
        for value in ("true", "1", " TRUE "):
            with self.subTest(value=value):
                self.assertEqual(RELEASE.attribution_layout(value), "expanded")
        for value in ("yes", "2", "compact", "false\ntrue", "$(false)"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                RELEASE.attribution_layout(value)

    def test_draft_layout_cannot_change_between_attempts(self):
        for body in (
            "",
            COMPACT_POLICY * 2,
            COMPACT_POLICY.replace("compact", "expanded"),
        ):
            with self.subTest(body=body), self.assertRaisesRegex(ValueError, "layout"):
                RELEASE.assert_release_policy({**DRAFT, "body": body}, "compact")

    def test_expanded_archives_require_explicit_expanded_policy(self):
        self.seed_archives("expanded")
        with self.assertRaisesRegex(ValueError, "layout"):
            self.publish()
        self.assertFalse(self.upload_calls)
        self.remote["body"] = COMPACT_POLICY.replace("compact", "expanded")
        self.publish("expanded")
        self.assertFalse(self.remote["draft"])

    def test_expanded_manifest_requires_legal_evidence_and_resolvable_references(self):
        target = RELEASE.TARGETS[0]
        for mutation in (
            "empty",
            "graphs",
            "web-ui",
            "packages",
            "notice",
            "runtime",
            "source",
        ):
            files = self.attribution_files(target, "expanded")
            manifest = json.loads(files["manifest.json"])
            if mutation == "empty":
                files = {}
                manifest["files"] = []
            elif mutation in ("graphs", "packages"):
                manifest[mutation] = []
            elif mutation == "web-ui":
                manifest["graphs"] = [
                    graph for graph in manifest["graphs"] if graph["name"] != "web-ui"
                ]
            elif mutation == "notice":
                manifest["packages"][0]["notices"] = ["missing"]
            elif mutation == "runtime":
                manifest["rust_runtime"] = []
            else:
                manifest["packages"][0]["selected_license"] = ["MPL-2.0"]
            files["manifest.json"] = json.dumps(manifest).encode()
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                RELEASE.validate_attribution(files, target, "expanded")

    def test_compact_manifest_rejects_wrong_target_missing_and_corrupt_files(self):
        target = RELEASE.TARGETS[0]
        for mutation in (
            "target",
            "missing",
            "corrupt",
            "extra",
            "evidence",
            "duplicate",
        ):
            files = self.attribution_files(target)
            manifest = json.loads(files["manifest.json"])
            if mutation == "target":
                manifest["target"] = RELEASE.TARGETS[1]
            elif mutation == "missing":
                del files["NOTICE"]
            elif mutation == "corrupt":
                files["NOTICE"] = b"changed"
            elif mutation == "extra":
                files["unexpected"] = b"extra"
            elif mutation == "evidence":
                manifest["evidence_manifest"]["sha256"] = "0" * 64
            else:
                manifest["files"].append(manifest["files"][0])
            files["manifest.json"] = json.dumps(manifest).encode()
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                RELEASE.validate_attribution(files, target, "compact")

    def test_empty_ancillary_notice_is_preserved_alongside_license_text(self):
        target = RELEASE.TARGETS[0]
        files = self.attribution_files(target, "expanded")
        manifest = json.loads(files.pop("manifest.json"))
        files["packages/fixture/AUTHORS"] = b""
        manifest["packages"][0]["notices"].append("packages/fixture/AUTHORS")
        manifest["files"] = self.file_records(files)
        files["manifest.json"] = json.dumps(manifest).encode()
        RELEASE.validate_attribution(files, target, "expanded")
        manifest["packages"][0]["notices"] = ["packages/fixture/AUTHORS"]
        files["manifest.json"] = json.dumps(manifest).encode()
        with self.assertRaisesRegex(ValueError, "Missing package legal notices"):
            RELEASE.validate_attribution(files, target, "expanded")

    def test_archives_reject_unsafe_members_before_publication(self):
        for name in (
            "../escape",
            "/absolute",
            "licenses/../escape",
            "C:/escape",
            "licenses\\escape",
        ):
            with (
                self.subTest(name=name),
                self.assertRaisesRegex(ValueError, "Unsafe archive"),
                tarfile.open(
                    fileobj=io.BytesIO(self.tar_bytes({name: b"bad"})), mode="r:gz"
                ) as archive,
            ):
                RELEASE.read_attribution(archive, "licenses/")

    def test_archive_binary_is_required_before_any_upload(self):
        target = RELEASE.TARGETS[0]
        for payload in (
            {},
            {"caudra": b""},
            {"caudra": b"binary", "unexpected": b"extra"},
        ):
            self.seed_archives()
            files = {
                f"licenses/{name}": data
                for name, data in self.attribution_files(target).items()
            }
            path = self.artifacts / f"caudra-{TAG}-{target}.tar.gz"
            path.write_bytes(self.tar_bytes(files | payload))
            with (
                self.subTest(payload=payload),
                self.assertRaisesRegex(ValueError, "binary/symbol inventory"),
            ):
                self.publish()
            self.assertFalse(self.upload_calls)
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE, tarfile.FIFOTYPE):
            output = io.BytesIO()
            with tarfile.open(fileobj=output, mode="w:gz") as archive:
                member = tarfile.TarInfo("licenses/NOTICE")
                member.type = kind
                member.linkname = "outside"
                archive.addfile(member)
            with (
                self.subTest(kind=kind),
                self.assertRaisesRegex(ValueError, "Unsafe archive type"),
                tarfile.open(
                    fileobj=io.BytesIO(output.getvalue()), mode="r:gz"
                ) as archive,
            ):
                RELEASE.read_attribution(archive, "licenses/")

    def test_source_requires_canonical_repository_tag_version_and_exact_checkout(self):
        with patch.object(
            RELEASE.subprocess, "check_output", return_value=f"{COMMIT}\n"
        ):
            self.assertEqual(
                RELEASE.validate_source(
                    "caudra/caudra", f"refs/tags/{TAG}", COMMIT, self.root
                ),
                TAG,
            )
            invalid = (
                ("fork/caudra", f"refs/tags/{TAG}", COMMIT),
                ("caudra/caudra", f"refs/heads/{TAG}", COMMIT),
                ("caudra/caudra", "refs/tags/v0.2.0", COMMIT),
                ("caudra/caudra", f"refs/tags/{TAG}", "main"),
                ("caudra/caudra", f"refs/tags/{TAG}", OTHER_COMMIT),
            )
            for repository, ref, sha in invalid:
                with (
                    self.subTest(repository=repository, ref=ref, sha=sha),
                    self.assertRaises(ValueError),
                ):
                    RELEASE.validate_source(repository, ref, sha, self.root)

    def test_persisted_format_changes_stop_validation(self):
        changed = "session-database changed from 43 to 44"
        failed = subprocess.CompletedProcess([], 1, stdout="", stderr=changed)
        with (
            patch.object(RELEASE.subprocess, "run", return_value=failed) as run,
            self.assertRaisesRegex(ValueError, changed),
        ):
            RELEASE.check_persisted_formats()
        self.assertEqual(
            run.call_args.args[0][1:], [str(RELEASE.PERSISTED_FORMATS), "check"]
        )
        passed = subprocess.CompletedProcess([], 0, stdout="", stderr="")
        with patch.object(RELEASE.subprocess, "run", return_value=passed):
            RELEASE.check_persisted_formats()

    def test_checked_in_workspace_packages_inherit_the_release_version(self):
        RELEASE.validate_workspace_versions(Path(__file__).resolve().parent.parent)

    def test_only_the_hakari_package_may_keep_its_generated_version(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text(
            manifest.read_text().replace(
                '"workcell/crates/tool-contract"]',
                '"workcell/crates/tool-contract", "workspace-hack"]',
            )
        )
        (self.root / "workspace-hack").mkdir()
        (self.root / "workspace-hack" / "Cargo.toml").write_text(
            '[package]\nname = "workspace-hack"\nversion = "0.1.0"\n'
        )
        with self.assertRaisesRegex(
            ValueError,
            re.escape(
                f"workspace-hack/Cargo.toml: {RELEASE.VERSION_INHERITANCE_ERROR}"
            ),
        ):
            RELEASE.validate_workspace_versions(self.root)
        config = self.root / RELEASE.HAKARI_CONFIG
        config.parent.mkdir()
        config.write_text('hakari-package = "workspace-hack"\n')
        self.assertEqual(RELEASE.validate_workspace_versions(self.root), TAG[1:])

    def test_source_rejects_independent_package_versions_even_when_labels_match(self):
        for member in (
            ".",
            "workcell/crates/workcell",
            "workcell/crates/tool-contract",
        ):
            path = Path(member) / "Cargo.toml"
            manifest = self.root / path
            original = manifest.read_text()
            for version in ('version = "0.1.0"', f'version = "{TAG[1:]}"', ""):
                with (
                    self.subTest(member=member, version=version),
                    patch.object(RELEASE.subprocess, "check_output") as checkout,
                    self.assertRaisesRegex(
                        ValueError,
                        re.escape(
                            f"{path.as_posix()}: {RELEASE.VERSION_INHERITANCE_ERROR}"
                        ),
                    ),
                ):
                    manifest.write_text(
                        original.replace("version.workspace = true", version)
                    )
                    RELEASE.validate_source(
                        RELEASE.REPOSITORY, f"refs/tags/{TAG}", COMMIT, self.root
                    )
                checkout.assert_not_called()
            manifest.write_text(original)

    def test_lightweight_and_annotated_tags_resolve_to_exact_commit(self):
        commit = {"object": {"type": "commit", "sha": COMMIT}}
        annotated = {"object": {"type": "tag", "sha": OTHER_COMMIT}}
        for responses in ([commit], [annotated, commit]):
            with patch.object(RELEASE, "api", side_effect=responses):
                RELEASE.assert_tag_commit(TAG, COMMIT)
        for responses in (
            [{"object": {"type": "commit", "sha": OTHER_COMMIT}}],
            [{"object": {"type": "tree", "sha": COMMIT}}],
            [annotated, annotated],
        ):
            with (
                patch.object(RELEASE, "api", side_effect=responses),
                self.assertRaises(ValueError),
            ):
                RELEASE.assert_tag_commit(TAG, COMMIT)

    def test_existing_release_must_be_mutable_draft_bound_to_source(self):
        RELEASE.assert_draft(DRAFT, TAG, COMMIT)
        for field, value in (
            ("draft", False),
            ("draft", None),
            ("immutable", True),
            ("immutable", None),
            ("target_commitish", "main"),
            ("target_commitish", OTHER_COMMIT),
            ("tag_name", "v0.2.0"),
            ("prerelease", False),
        ):
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                RELEASE.assert_draft({**DRAFT, field: value}, TAG, COMMIT)

    def test_prepare_reuses_matching_draft_without_mutation(self):
        with (
            patch.object(RELEASE, "existing_draft", return_value=DRAFT),
            patch.object(RELEASE, "api") as api,
            patch.object(RELEASE, "gh") as gh,
        ):
            RELEASE.prepare(TAG, COMMIT)
            api.assert_not_called()
            gh.assert_not_called()

    def create_draft(self, stored):
        created = []

        def fake_api(path, payload=None, method="PATCH"):
            if path.startswith("git/ref/tags/"):
                return {"object": {"type": "commit", "sha": COMMIT}}
            if path == "releases":
                created.append((method, payload))
                return {"id": DRAFT["id"]}
            self.assertEqual((path, payload), (f"releases/{DRAFT['id']}", None))
            return copy.deepcopy(stored)

        with (
            patch.object(RELEASE, "existing_draft", side_effect=[None]),
            patch.object(RELEASE, "api", side_effect=fake_api),
            patch.object(RELEASE, "gh") as gh,
        ):
            RELEASE.prepare(TAG, COMMIT)
        gh.assert_not_called()
        return created

    def test_prepare_creates_explicit_preview_not_latest(self):
        self.assertEqual(
            self.create_draft(DRAFT),
            [
                (
                    "POST",
                    {
                        "tag_name": TAG,
                        "target_commitish": COMMIT,
                        "name": TITLE,
                        "body": RELEASE.release_notes(TAG),
                        "draft": True,
                        "prerelease": True,
                        "make_latest": "false",
                    },
                )
            ],
        )

    def test_prepare_checks_the_created_draft_by_id_not_the_release_list(self):
        for field, value in (
            ("draft", False),
            ("target_commitish", OTHER_COMMIT),
            ("body", ""),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.create_draft({**DRAFT, field: value})

    def test_latest_uses_semver_not_lexical_or_release_creation_order(self):
        def stable(tag, **overrides):
            return {"tag_name": tag, "draft": False, "prerelease": False, **overrides}

        cases = (
            (TAG, [], False),
            ("v0.2.0", [], True),
            ("v0.2.0", [stable("v0.1.99")], True),
            ("v0.2.0", [stable("v0.2.1")], False),
            ("v0.9.0", [stable("v0.10.0"), stable("v0.8.0")], False),
            ("v0.10.0", [stable("v0.9.0")], True),
            ("v0.2.0", [stable("v1.0.0", draft=True)], True),
            ("v0.2.0", [stable("v1.0.0-rc.1", prerelease=True)], True),
            ("v0.2.0", [stable("v1.0.0-rc.1")], True),
            ("v0.2.0", [stable("unrelated-tag")], True),
            ("v0.2.0+build.1", [stable("v0.3.0+build.2")], False),
        )
        for tag, published, expected in cases:
            with self.subTest(tag=tag, published=published):
                self.assertEqual(RELEASE.make_latest(tag, published), expected)

    def test_inventory_and_checksums_are_exact_and_deterministic(self):
        names = RELEASE.asset_names(TAG)
        self.assertEqual(len(names), 13)
        self.assertIn(APK, names)
        self.assertEqual(names, sorted(set(names)))
        self.assertEqual(sum(name.endswith("-symbols.tar.gz") for name in names), 5)
        self.assertIn(f"caudra-{TAG}-x86_64-pc-windows-msvc.zip", names)
        for name in reversed(names):
            (self.artifacts / name).write_bytes(name.encode())
        RELEASE.assert_inventory(self.artifacts, names)
        expected = "".join(
            f"{hashlib.sha256(name.encode()).hexdigest()}  {name}\n" for name in names
        ).encode()
        self.assertEqual(RELEASE.checksums(self.artifacts, TAG), expected)
        (self.artifacts / RELEASE.CHECKSUMS).write_bytes(expected)
        self.assertEqual(RELEASE.checksums(self.artifacts, TAG), expected)
        with self.assertRaisesRegex(ValueError, INVENTORY_ERROR):
            RELEASE.assert_inventory(self.artifacts, names)
        (self.artifacts / RELEASE.CHECKSUMS).unlink()
        (self.artifacts / names[0]).unlink()
        with self.assertRaisesRegex(ValueError, INVENTORY_ERROR):
            RELEASE.assert_inventory(self.artifacts, names)
        (self.artifacts / names[0]).touch()
        with self.assertRaisesRegex(ValueError, "nonempty regular file"):
            RELEASE.assert_inventory(self.artifacts, names)

    def test_complete_preview_publication_verifies_downloaded_bytes(self):
        self.seed_archives()
        self.publish()
        self.assertEqual(len(self.uploaded), 14)
        self.assertEqual(self.uploaded[APK], APK_BYTES)
        self.assertEqual(
            self.uploaded["install.sh"], (self.root / "install.sh").read_bytes()
        )
        self.assertEqual(
            self.uploaded[RELEASE.CHECKSUMS], RELEASE.checksums(self.artifacts, TAG)
        )
        self.assertEqual(
            self.publications,
            [
                {
                    "name": TITLE,
                    "body": RELEASE.release_notes(TAG)
                    + f"\n**Android APK:** `{APK}` version {TAG[1:]}.\n",
                    "draft": False,
                    "prerelease": True,
                    "make_latest": "false",
                }
            ],
        )
        before = self.upload_calls.copy()
        with self.assertRaisesRegex(ValueError, PUBLISHED_ERROR):
            self.publish()
        self.assertEqual(self.upload_calls, before)

    def test_reuse_reports_the_first_shipping_version(self):
        self.seed_archives()
        first = "v0.1.0-preview.1"
        self.publish(
            published=[published_apk("v0.1.0-preview.2")],
            previous=APK_DIGEST,
            shipping=first,
        )
        self.assertIn(
            f"version {first[1:]}. No Android changes", self.publications[0]["body"]
        )

    def test_stale_android_plan_and_swapped_apk_stop_before_upload(self):
        self.seed_archives()
        with self.assertRaisesRegex(ValueError, "changed during build"):
            self.publish(published=[published_apk("v0.1.0-preview.1")])
        (self.artifacts / APK).write_bytes(b"not verified")
        with self.assertRaisesRegex(ValueError, "verified artifact"):
            self.publish()
        self.assertFalse(self.upload_calls)

    def test_published_or_immutable_retries_never_upload(self):
        self.seed_archives()
        for changes in ({"draft": False}, {"immutable": True}):
            self.remote = {**copy.deepcopy(DRAFT), **changes}
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.publish()
            self.assertFalse(self.upload_calls)
            self.assertFalse(self.publications)

    def test_recheck_between_uploads_stops_if_draft_was_published(self):
        self.seed_archives()
        self.publish_after_upload = True
        with self.assertRaisesRegex(ValueError, PUBLISHED_ERROR):
            self.publish()
        self.assertEqual(len(self.upload_calls), 1)
        self.assertFalse(self.publications)

    def test_failed_upload_leaves_draft_and_fresh_retry_completes(self):
        self.seed_archives()
        self.fail_upload = "install.ps1"
        with self.assertRaisesRegex(RuntimeError, UPLOAD_ERROR):
            self.publish()
        self.assertTrue(self.remote["draft"])
        self.assertFalse(self.publications)
        self.assertTrue(self.uploaded)
        self.fail_upload = None
        for name in (*RELEASE.INSTALLERS, RELEASE.CHECKSUMS):
            (self.artifacts / name).unlink()
        self.publish()
        self.assertFalse(self.remote["draft"])

    def test_corrupted_remote_assets_are_never_published(self):
        self.seed_archives()
        self.corrupt_download = True
        with self.assertRaisesRegex(ValueError, "checksums do not match"):
            self.publish()
        self.assertFalse(self.publications)
        self.assertTrue(self.remote["draft"])

    def test_missing_archive_fails_before_any_upload(self):
        with self.assertRaisesRegex(ValueError, INVENTORY_ERROR):
            self.publish()
        self.assertFalse(self.upload_calls)

    def test_unexpected_remote_asset_is_not_deleted_or_published(self):
        self.seed_archives()
        self.remote["assets"] = [{"name": "unexpected.txt"}]
        with self.assertRaisesRegex(ValueError, "unexpected assets"):
            self.publish()
        self.assertFalse(self.upload_calls)
        self.assertFalse(self.publications)

    def test_api_failure_is_not_mistaken_for_missing_release(self):
        with (
            patch.object(RELEASE, "assert_tag_commit"),
            patch.object(
                RELEASE, "releases", side_effect=subprocess.CalledProcessError(1, "gh")
            ),
            patch.object(RELEASE, "gh") as gh,
        ):
            with self.assertRaises(subprocess.CalledProcessError):
                RELEASE.prepare(TAG, COMMIT)
            gh.assert_not_called()

    def test_release_listing_includes_all_pages(self):
        with patch.object(
            RELEASE, "gh", return_value='[[{"id": 1}], [{"id": 2}]]'
        ) as gh:
            self.assertEqual(RELEASE.releases(), [{"id": 1}, {"id": 2}])
            self.assertIn("--paginate", gh.call_args.args)


def published_apk(tag, checksum=APK_DIGEST):
    return {
        "draft": False,
        "prerelease": RELEASE.version(tag)[1] is not None,
        "tag_name": tag,
        "assets": [
            {
                "name": RELEASE.android_asset(tag),
                "state": "uploaded",
                "digest": f"sha256:{checksum}",
            }
        ],
    }


class AndroidReleaseTests(unittest.TestCase):
    def test_android_inputs_ignore_the_tag_tests_and_other_channels(self):
        def inputs(*paths, tag=TAG):
            tracked = "\0".join(f"caudra-android/app/src/{path}" for path in paths)
            with (
                patch.object(subprocess, "check_output", return_value=tracked.encode()),
                patch.object(ANDROID, "digest", return_value=APK_DIGEST),
            ):
                return ANDROID.fingerprint(tag)

        baseline = inputs("main/Main.kt")
        self.assertEqual(
            baseline,
            inputs(
                "main/Main.kt",
                "test/MainTest.kt",
                "androidTest/MainTest.kt",
                "dev/strings.xml",
                "release/strings.xml",
                tag="v0.2.0-rc.2",
            ),
        )
        for path in (
            "main/assets/help.md",
            "preview/strings.xml",
            "embedded/AndroidManifest.xml",
        ):
            self.assertNotEqual(baseline, inputs("main/Main.kt", path))
        self.assertNotEqual(baseline, inputs("main/Main.kt", tag="v0.2.0"))

    def test_build_tools_37_signer_must_match_the_pin(self):
        line = f"V3.0 Signer: certificate SHA-256 digest: {APK_DIGEST}\n"
        with (
            patch.dict(os.environ, ANDROID_HOME="sdk", ANDROID_CERT_SHA256=APK_DIGEST),
            patch.object(subprocess, "check_output", return_value=line) as verify,
        ):
            ANDROID.verify_signature(Path(APK))
            for output in ("", line * 2, line.replace(APK_DIGEST, "a" * 64)):
                verify.return_value = output
                with self.assertRaisesRegex(ValueError, "signing certificate"):
                    ANDROID.verify_signature(Path(APK))

    def test_channels_use_independent_keys_and_assets(self):
        self.assertEqual(RELEASE.android_asset("v1.0.0-rc.1"), APK)
        self.assertEqual(RELEASE.android_asset("v1.0.0"), "caudra-android.apk")
        with patch.dict(
            os.environ,
            ANDROID_PREVIEW_CERT_SHA256="a" * 64,
            ANDROID_STABLE_CERT_SHA256="",
        ):
            self.assertEqual(RELEASE.android_certificate(TAG), "a" * 64)
            with self.assertRaisesRegex(ValueError, "ANDROID_STABLE_CERT_SHA256"):
                RELEASE.android_certificate("v1.0.0")
            os.environ["ANDROID_STABLE_CERT_SHA256"] = "A" * 64
            with self.assertRaisesRegex(ValueError, "separate"):
                RELEASE.android_certificate(TAG)

    def test_previous_apk_is_the_newest_published_in_channel(self):
        prior = published_apk("v0.3.0-preview.10")
        other = [published_apk("v0.3.0"), DRAFT, {**DRAFT, "draft": False}]
        tag = "v0.3.0-preview.11"
        self.assertEqual(RELEASE.previous_apk(tag, other), ("", "none"))
        candidates = [prior, *other, published_apk("v0.3.0-preview.9")]
        self.assertEqual(
            RELEASE.previous_apk(tag, candidates), (prior["tag_name"], APK_DIGEST)
        )
        with self.assertRaisesRegex(ValueError, "already published"):
            RELEASE.previous_apk("v0.3.0-preview.8", candidates)
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            RELEASE.previous_apk(
                tag, [{**prior, "body": RELEASE.ANDROID_PREFIX, "assets": []}]
            )

    def test_reuse_keeps_bytes_and_code_while_changes_increment_once(self):
        def download(*args):
            (Path(args[-1]) / APK).write_bytes(APK_BYTES)

        for unchanged in (True, False):
            with (
                self.subTest(unchanged=unchanged),
                tempfile.TemporaryDirectory() as tmp,
                patch.dict(os.environ, ANDROID_CERT_SHA256="a" * 64),
                patch.object(ANDROID, "CANDIDATE", Path(tmp) / "candidate.apk"),
                patch.object(ANDROID, "releases", return_value=[published_apk(TAG)]),
                patch.object(ANDROID, "gh", side_effect=download),
                patch.object(ANDROID, "verify_signature") as verify,
                patch.object(ANDROID, "identity", return_value=(TAG[1:], 7, "old")),
                patch.object(
                    ANDROID, "fingerprint", return_value="old" if unchanged else "new"
                ),
                patch.object(ANDROID, "output") as output,
            ):
                next_tag = "v0.2.0-preview.2"
                ANDROID.plan(next_tag)
                verify.assert_called_once()
                output.assert_called_once_with(
                    previous=APK_DIGEST,
                    name=(TAG if unchanged else next_tag)[1:],
                    code=7 if unchanged else 8,
                    reuse=str(unchanged).lower(),
                )
                if unchanged:
                    self.assertEqual(ANDROID.CANDIDATE.read_bytes(), APK_BYTES)
                else:
                    self.assertFalse(ANDROID.CANDIDATE.exists())


class ReleaseWorkflowTests(unittest.TestCase):
    def test_android_signs_on_a_fresh_runner_only_for_new_builds(self):
        _, jobs = self.workflow("release")
        self.assertIn("if: steps.plan.outputs.reuse == 'false'", jobs["android"])
        self.assertNotIn("secrets.", jobs["android"])
        signing = jobs["sign-android"]
        self.assertIn(
            "environment: android-${{ needs.validate.outputs.android-channel }}",
            signing,
        )
        self.assertIn("if: needs.android.outputs.reuse == 'false'", signing)
        self.assertNotIn("gradlew", signing)
        self.assertIn("scripts/android_release.py verify", signing)
        self.assertIn("needs.sign-android.outputs.sha256", jobs["publish"])

    def test_actions_use_node24_versions_and_ubuntu_is_pinned(self):
        versions = {
            "actions/cache/restore": CACHE_ACTION_VERSION,
            "actions/cache/save": CACHE_ACTION_VERSION,
            "actions/checkout": "v7",
            "dorny/paths-filter": "v4",
            "actions/upload-artifact": "v7",
            "actions/download-artifact": "v8",
            "actions/create-github-app-token": "v3",
            "actions/setup-python": "v7",
            "nixbuild/nix-quick-install-action": "v36",
        }
        for workflow in (
            *WORKFLOWS.glob("*.yml"),
            *WORKFLOWS.parent.glob("actions/**/action.yml"),
        ):
            with self.subTest(workflow=workflow.name):
                text = workflow.read_text()
                self.assertNotRegex(
                    text, r"(?m)^\s*(?:runs-on|runner):\s*ubuntu-latest\s*$"
                )
                for action, version in re.findall(r"uses:\s*([^\s@]+)@([^\s]+)", text):
                    if action in versions:
                        self.assertEqual(version, versions[action], action)

    def workflow(self, name):
        text = (WORKFLOWS / f"{name}.yml").read_text()
        header, jobs = text.split("\njobs:\n", 1)
        sections = re.split(r"(?m)^  ([a-z][a-z0-9-]*):\n", jobs)[1:]
        return header, dict(zip(sections[::2], sections[1::2], strict=True))

    def test_heavy_jobs_use_resolved_runners_without_moving_control_jobs(self):
        roles = {
            "rust": {
                "lint": "linux_x64",
                "test": "linux_x64_heavy",
                "workcell-native": "linux_x64",
                "build": "linux_x64_heavy",
                "macos": "macos_arm64",
                "windows": "windows_x64",
            },
            "nix": {"build": "linux_x64"},
        }
        for workflow, runners in roles.items():
            _, jobs = self.workflow(workflow)
            for job, body in jobs.items():
                with self.subTest(workflow=workflow, job=job):
                    expected = "ubuntu-24.04"
                    if job in runners:
                        expected = (
                            "${{ fromJSON(needs.changes.outputs.runners)."
                            + runners[job]
                            + " }}"
                        )
                    self.assertEqual(
                        re.findall(r"(?m)^    runs-on: (.+)$", body), [expected]
                    )
        _, jobs = self.workflow("release")
        targets = {}
        for job, body in jobs.items():
            if job in ("build-linux", "build-other"):
                self.assertIn(
                    "runs-on: ${{ fromJSON(needs.validate.outputs.runners)[matrix.runner] }}",
                    body,
                )
                self.assertIn(
                    "needs: [validate, create-release, computer-catalog]", body
                )
                entries = re.findall(r"- target: (\S+)\n\s+runner: (\S+)", body)
                for target, runner in entries:
                    self.assertNotIn(target, targets)
                    targets[target] = runner
            elif job == "computer-images":
                self.assertIn(
                    "runs-on: ${{ fromJSON(needs.validate.outputs.runners)[matrix.runner] }}",
                    body,
                )
            elif "runs-on:" in body:
                self.assertEqual(
                    re.findall(r"(?m)^    runs-on: (\S+)$", body),
                    ["ubuntu-24.04"],
                )
        self.assertEqual(
            targets,
            {
                "x86_64-unknown-linux-musl": "linux_x64_heavy",
                "aarch64-unknown-linux-musl": "linux_arm64",
                "x86_64-apple-darwin": "macos_x64",
                "aarch64-apple-darwin": "macos_arm64",
                "x86_64-pc-windows-msvc": "windows_x64",
            },
        )

    def test_runner_profiles_resolve_once_in_control_jobs_without_shell_interpolation(
        self,
    ):
        for workflow, control in (
            ("rust", "changes"),
            ("nix", "changes"),
            ("release", "validate"),
        ):
            with self.subTest(workflow=workflow):
                header, jobs = self.workflow(workflow)
                body = jobs[control]
                invocation = 'run: python3 scripts/ci-runners.py >> "$GITHUB_OUTPUT"'
                self.assertEqual("".join(jobs.values()).count(invocation), 1)
                self.assertIn(invocation, body)
                self.assertIn("run: python3 scripts/test-ci-runners.py", body)
                self.assertIn("id: runners", body)
                for output in ("profile", "runners"):
                    self.assertIn(
                        f"{output}: ${{{{ steps.runners.outputs.{output} }}}}", body
                    )
                selection = "vars.CAUDRA_RUNNER_PROFILE || 'github'"
                if control == "changes":
                    selection = "inputs.runner-profile || " + selection
                    self.assertIn(
                        "runner-profile:\n        required: false\n        type: string",
                        header,
                    )
                    for path in (
                        "scripts/ci-runners.py",
                        "scripts/test-ci-runners.py",
                        "scripts/test-release.py",
                    ):
                        self.assertIn(f'- "{path}"', body)
                    self.assertLess(body.index(invocation), body.index("id: filter"))
                self.assertIn(
                    "env:\n          CAUDRA_RUNNER_PROFILE: ${{ " + selection + " }}",
                    body,
                )
                self.assertEqual(
                    "".join(jobs.values()).count("vars.CAUDRA_RUNNER_PROFILE"), 1
                )
        _, release = self.workflow("release")
        for workflow in ("rust", "nix"):
            self.assertIn(
                "runner-profile: ${{ needs.validate.outputs.profile }}",
                release[f"verify-{workflow}"],
            )

    def test_native_jobs_select_supported_python_before_scripts_and_guest(self):
        setup = (
            "uses: actions/setup-python@v7\n"
            "        with:\n"
            '          python-version: "3.15.1"\n'
        )
        for workflow in ("rust", "release"):
            _, jobs = self.workflow(workflow)
            for job, body in jobs.items():
                if JS_GUEST_USE not in body:
                    continue
                with self.subTest(workflow=workflow, job=job):
                    self.assertEqual(body.count(setup), 1)
                    for use in GUEST_USES:
                        self.assertLess(body.index(setup), body.index(use))
                    for invocation in re.finditer(r"\bpython3\s", body):
                        self.assertLess(body.index(setup), invocation.start())

    def test_python_verification_versions_match_release_and_keep_compatibility_lane(
        self,
    ):
        header, python = self.workflow("python")
        _, release = self.workflow("release")
        pins = r"(?m)^\s+(RUFF_VERSION|TY_VERSION): (\S+)$"
        self.assertEqual(
            dict(re.findall(pins, header)),
            dict(re.findall(pins, release["verify-python"])),
        )
        self.assertIn('python: ["3.13", "3.15.1"]', python["distribution"])
        self.assertIn("python-version: ${{ matrix.python }}", python["distribution"])
        setup = (
            "uses: actions/setup-python@v7\n"
            "        with:\n"
            '          python-version: "3.15.1"\n'
        )
        for job in (
            python["website-docs"],
            python["lint"],
            python["typecheck"],
            release["verify-python"],
        ):
            self.assertEqual(job.count(setup), 1)
            self.assertLess(job.index(setup), job.index("run:"))

    def test_native_installer_gates_provision_shells_and_reject_skipped_coverage(self):
        provision = "name: Provision macOS installer shells"
        suite = "name: Test native platform installer without skipped coverage"
        provisioning = textwrap.dedent("""\
            if ! command -v fish >/dev/null 2>&1; then
              curl -fsSL --retry 5 --retry-all-errors -o "$RUNNER_TEMP/fish.pkg" \\
                "https://github.com/fish-shell/fish-shell/releases/download/$FISH_VERSION/fish-$FISH_VERSION.pkg"
              echo "$FISH_PKG_SHA256  $RUNNER_TEMP/fish.pkg" | shasum -a 256 -c -
              sudo installer -pkg "$RUNNER_TEMP/fish.pkg" -target /
            fi
            for shell in sh bash zsh fish; do
              command -v "$shell"
            done
        """)
        guards = textwrap.dedent("""\
            grep -Eq '^Ran [1-9][0-9]* tests? in ' "$RUNNER_TEMP/installer-tests.log"
            ! grep -q 'skipped=' "$RUNNER_TEMP/installer-tests.log"
        """)
        for workflow, job in (("rust", "macos"), ("release", "build-other")):
            with self.subTest(workflow=workflow):
                _, jobs = self.workflow(workflow)
                body = jobs[job]
                steps = re.split(r"(?m)^      - ", body)
                provision_step = next(
                    step for step in steps if step.startswith(provision)
                )
                suite_step = next(step for step in steps if step.startswith(suite))
                for step in (provision_step, suite_step):
                    self.assertIn("shell: bash\n", step)
                provision_header, provision_run = provision_step.split(
                    "        run: |\n"
                )
                suite_header, suite_run = suite_step.split("        run: |\n")
                self.assertEqual(
                    textwrap.dedent(provision_run).strip(), provisioning.strip()
                )
                self.assertNotIn("if:", suite_header)
                self.assertEqual(
                    [
                        step.partition("\n")[0]
                        for step in steps
                        if "continue-on-error:" in step
                    ],
                    ["name: Upload build timings"] if workflow == "release" else [],
                )
                if workflow == "release":
                    self.assertIn("if: runner.os == 'macOS'\n", provision_header)
                    selection = textwrap.dedent("""\
                        suite=InstallTests
                        if [[ "${{ runner.os }}" == "Windows" ]]; then
                          python3 -c 'import shutil, sys; sys.exit(0 if shutil.which("pwsh") else "Native PowerShell is required")'
                          suite=PowerShellTests
                        fi
                    """)
                    argument = '"$suite"'
                else:
                    self.assertNotIn("if:", provision_header)
                    self.assertIn('- "scripts/test-install.py"', jobs["changes"])
                    selection = ""
                    argument = "InstallTests"
                self.assertEqual(
                    textwrap.dedent(suite_run).strip(),
                    selection
                    + f"python3 scripts/test-install.py {argument} 2>&1 "
                    + '| tee "$RUNNER_TEMP/installer-tests.log"\n'
                    + guards.strip(),
                )
                self.assertLess(body.index(provision), body.index(suite))
                for use in GUEST_USES:
                    self.assertLess(body.index(suite), body.index(use))

    def test_release_requires_reusable_rust_nix_and_python_before_drafting(self):
        header, jobs = self.workflow("release")
        for name in ("rust", "nix"):
            job = jobs[f"verify-{name}"]
            self.assertIn(f"uses: ./.github/workflows/{name}.yml", job)
            self.assertIn("needs: validate", job)
            self.assertIn("source-sha: ${{ github.sha }}", job)
        self.assertIn(
            "needs: [validate, verify-rust, verify-nix, verify-python]",
            jobs["create-release"],
        )
        self.assertIn("needs: validate", jobs["verify-python"])
        for command in (
            "ruff format --check scripts/",
            "make pylint distribution-tests",
            "python3 scripts/test-update-website-docs.py",
        ):
            self.assertIn(command, jobs["verify-python"])
        self.assertNotIn("cargo ", jobs["verify-python"])
        self.assertNotIn("nix build", jobs["verify-python"])
        self.assertNotIn("actions: write", header)
        self.assertEqual(
            [name for name, body in jobs.items() if "actions: write" in body],
            ["verify-nix"],
        )

    def selections(self, jobs):
        selections = {}
        for job, body in jobs.items():
            if job in ("changes", "ci-pass"):
                continue
            self.assertRegex(body, r"needs: (changes|\[changes, )")
            groups = re.findall(
                r"(?m)^    if: needs\.changes\.outputs\.([a-z]+) == 'true'$", body
            )
            self.assertEqual(len(groups), 1, job)
            selections[job] = groups[0]
        return selections

    def test_reusable_calls_force_all_gates_at_the_callers_exact_commit(self):
        for name, groups in (("rust", ["desktop", "android"]), ("nix", ["code"])):
            with self.subTest(workflow=name):
                header, jobs = self.workflow(name)
                self.assertIn("workflow_call:", header)
                self.assertIn("source-sha:\n        required: true", header)
                self.assertIn('CAUDRA_ENABLE_UPDATE_CHECK: "0"', header)
                self.assertIn("pull_request:", header)
                self.assertIn("push:", header)
                changes = jobs["changes"]
                self.assertEqual(
                    re.findall(
                        r"(?m)^      ([a-z]+): \$\{\{ \(inputs\.source-sha != '' "
                        r"\|\| steps\.filter\.outcome == 'skipped'\) && 'true' "
                        r"\|\| steps\.filter\.outputs\.\1 \}\}$",
                        changes,
                    ),
                    groups,
                )
                self.assertEqual(
                    re.findall(r"(?m)^            ([a-z]+):$", changes), groups
                )
                self.assertEqual(set(self.selections(jobs).values()), set(groups))
                self.assertIn('test "$SOURCE_SHA" = "$GITHUB_SHA"', changes)
                self.assertIn(
                    "SOURCE_SHA: ${{ inputs.source-sha || github.sha }}", changes
                )
                self.assertIn("uses: dorny/paths-filter@v4", changes)
                self.assertIn(
                    "if: inputs.source-sha == '' && (github.event_name != 'pull_request' || "
                    "(github.event.pull_request.changed_files > 0 && github.event.pull_request.changed_files < 3000))",
                    changes,
                )
                for job, body in jobs.items():
                    for checkout in body.split("uses: actions/checkout@v7")[1:]:
                        self.assertTrue(
                            checkout.startswith(
                                "\n        with:\n          ref: ${{ github.sha }}\n"
                                "          persist-credentials: false\n"
                            ),
                            job,
                        )

    def test_reusable_aggregates_require_selected_jobs_and_skip_only_unselected_ones(
        self,
    ):
        for name in ("rust", "nix"):
            with self.subTest(workflow=name):
                _, jobs = self.workflow(name)
                aggregate = jobs["ci-pass"]
                needs = re.search(r"needs: \[([^\]]+)\]", aggregate)
                if needs is None:
                    self.fail("Aggregate must declare every prerequisite")
                self.assertEqual(
                    {job.strip() for job in needs[1].split(",")},
                    set(jobs) - {"ci-pass"},
                )
                self.assertIn("    if: always()\n", aggregate)
                self.assertNotIn("continue-on-error", aggregate)
                steps = aggregate.split("\n      - ")[1:]
                self.assertEqual(len(steps), 3)
                self.assertTrue(steps[0].startswith("uses: actions/checkout@v7"))
                self.assertEqual(steps[1], "run: python3 scripts/test-ci-gate.py")
                command, environment = steps[2].split("\n        env:\n")
                arguments = re.sub(r"^run: (>-)?", "", command).split()
                self.assertEqual(arguments[:2], ["python3", "scripts/ci-gate.py"])
                gated = {
                    job: group
                    for group, members in (
                        argument.split("=") for argument in arguments[2:]
                    )
                    for job in members.split(",")
                }
                self.assertEqual(gated, self.selections(jobs))
                self.assertEqual(
                    environment.split("\n"),
                    [
                        "          NEEDS: ${{ toJSON(needs) }}",
                        "          FORCED: ${{ inputs.source-sha != '' }}",
                        "",
                    ],
                )

    def test_only_superseded_pull_request_validation_runs_are_cancelled(self):
        for name in (
            "rust",
            "nix",
            "python",
            "syntax-parity",
            "grammar-fuzz",
            "computer-images",
        ):
            with self.subTest(workflow=name):
                header, _ = self.workflow(name)
                self.assertEqual(header.count("concurrency:"), 1)
                self.assertIn(
                    "\nconcurrency:\n"
                    f"  group: {name}-${{{{ github.event_name == 'pull_request' && "
                    "format('pr-{0}', github.event.pull_request.number) || "
                    "format('run-{0}', github.run_id) }}\n"
                    "  cancel-in-progress: ${{ github.event_name == 'pull_request' }}\n",
                    header,
                )
        for workflow in WORKFLOWS.glob("*.yml"):
            with self.subTest(workflow=workflow.name):
                self.assertNotRegex(workflow.read_text(), r"cancel-in-progress: true")

    def test_ci_caches_are_written_only_from_main_pushes(self):
        main = "github.event_name == 'push' && github.ref == 'refs/heads/main'"
        _, nix = self.workflow("nix")
        store = nix["build"].split("uses: nix-community/cache-nix-action@v7\n", 1)[1]
        store = store.split("\n      - ", 1)[0]
        for setting in (
            f"save: ${{{{ {main} }}}}",
            f"purge: ${{{{ {main} }}}}",
            "restore-prefixes-first-match: nix-${{ runner.os }}-",
        ):
            self.assertIn(setting, store)
        _, rust = self.workflow("rust")
        e2e = rust["web-e2e"]
        self.assertNotIn("permissions:", e2e)
        self.assertEqual(
            re.findall(r"uses: (actions/cache[^\s]*)", e2e),
            [
                f"actions/cache/restore@{CACHE_ACTION_VERSION}",
                f"actions/cache/save@{CACHE_ACTION_VERSION}",
            ],
        )
        save = e2e.split(f"uses: actions/cache/save@{CACHE_ACTION_VERSION}\n", 1)[1]
        self.assertEqual(
            save.split("\n      - ", 1)[0].splitlines(),
            [
                (
                    f"        if: {main} && matrix.shard == 1 "
                    "&& steps.chromium.outputs.cache-hit != 'true'"
                ),
                "        with:",
                "          key: ${{ steps.chromium.outputs.cache-primary-key }}",
                "          path: ~/.cache/ms-playwright",
            ],
        )
        order = (
            "id: chromium",
            "playwright install --with-deps chromium",
            "uses: actions/cache/save@",
            "name: Run the browser specs",
        )
        positions = [e2e.index(step) for step in order]
        self.assertEqual(positions, sorted(positions))

    def test_existing_platform_and_locked_source_gates_are_preserved(self):
        _, rust = self.workflow("rust")
        self.assertIn('".config/nextest.toml"', rust["changes"])
        self.assertEqual(
            set(rust),
            {
                "changes",
                "web-assets",
                "mobile",
                "fmt",
                "fmt-lua",
                "lint",
                "test",
                "machete",
                "advisories",
                "workcell-native",
                "build",
                "web-e2e",
                "macos",
                "windows",
                "ci-pass",
            },
        )
        for command in (
            "staged_files_keep_exact_permission_bits",
            "metadata_descriptors_refuse_unsupported_platforms",
            "directory_ancestry_respects_sticky_permissions",
            "make check ARGS=--locked",
            "python3 scripts/serve-smoke.py target/debug/caudra",
        ):
            self.assertIn(command, rust["macos"])
        for job in ("lint", "windows"):
            for use in GUEST_USES:
                self.assertIn(use, rust[job])
            self.assertIn(
                "cargo clippy --locked --all --tests -- -D warnings", rust[job]
            )
            self.assertIn(
                "cargo clippy --locked --all --tests --features caudra-serve/web-ui -- -D warnings",
                rust[job],
            )
            self.assertIn("uses: ./.github/actions/web-ui", rust[job])
        for job in ("test", "build", "macos"):
            self.assertIn("uses: ./.github/actions/web-ui", rust[job])
        self.assertIn(
            'make test-all ARGS="--locked --no-fail-fast --partition count:$SHARD/$SHARDS"',
            rust["test"],
        )
        self.assertIn("cargo run --locked -p caudra-docgen -- --check", rust["test"])
        self.assertEqual(rust["test"].count("name: Run make gen-docs-check"), 1)
        self.assertIn("make check build ARGS=--locked", rust["build"])
        self.assertIn("make -C workcell check-native", rust["workcell-native"])
        for body in rust.values():
            for command in re.findall(
                r"cargo (?:clippy|check|test|run|build) [^\n]+", body
            ):
                self.assertIn("--locked", command)
        _, nix = self.workflow("nix")
        for command in (
            "nix build --no-update-lock-file .#checks.x86_64-linux.git-dep-hashes",
            "nix build --no-update-lock-file .#checks.x86_64-linux.fmt",
            " .#default; do\n",
            '  nix build --no-update-lock-file --cores 2 -L "$target"\n',
            "            max-jobs = 1\n",
        ):
            self.assertIn(command, nix["build"])
        swap_commands = (
            'swapfile="$RUNNER_TEMP/caudra-nix.swap"',
            'sudo dd if=/dev/zero of="$swapfile" bs=1M count=8192 oflag=direct status=none',
            'sudo chmod 600 "$swapfile"',
            'sudo mkswap "$swapfile"',
            'sudo swapon "$swapfile"',
            "uses: nixbuild/nix-quick-install-action@v36",
            "nix_version: 2.35.6",
        )
        positions = [nix["build"].index(command) for command in swap_commands]
        self.assertEqual(positions, sorted(positions))

    def test_swap_files_are_written_out_before_use(self):
        for path in WORKFLOWS.glob("*.yml"):
            self.assertNotIn("fallocate -l", path.read_text(), path.name)

    def test_release_fetches_and_attributes_every_graph_before_the_long_build(self):
        _, jobs = self.workflow("release")
        commands = (
            "cargo fetch --locked --manifest-path Cargo.toml",
            GUEST_FETCH,
            SYNTAX_GUEST_FETCH,
            "python3 scripts/build-attribution.py \\",
            (
                "cargo build --locked --release -p caudra -p caudra-workcell "
                "--features caudra-serve/web-ui "
                "--bin caudra --bin js-runtime-smoke --target ${{ matrix.target }}"
            ),
        )
        for job in ("build-linux", "build-other"):
            with self.subTest(job=job):
                lines = [
                    re.sub(
                        r"^python3 scripts/time-command\.py [\w-]+ ", "", line.strip()
                    ).removesuffix(" --timings")
                    for line in jobs[job].splitlines()
                ]
                for command in commands:
                    self.assertEqual(lines.count(command), 1, command)
                positions = [lines.index(command) for command in commands]
                self.assertEqual(positions, sorted(positions))
                build = (
                    "Build in Alpine container"
                    if job == "build-linux"
                    else "- name: Build\n"
                )
                for use in GUEST_USES:
                    self.assertLess(jobs[job].index(use), jobs[job].index(build))

    def test_built_binary_version_must_match_release_tag(self):
        _, jobs = self.workflow("release")
        for job in ("build-linux", "build-other"):
            self.assertIn("--version)", jobs[job])
            self.assertIn("${GITHUB_REF_NAME#v}", jobs[job])
        self.assertIn("-e GITHUB_REF_NAME", jobs["build-linux"])

    def test_signing_follows_strip_and_verifies_the_archived_mac_binary(self):
        _, jobs = self.workflow("release")
        job = jobs["build-other"]
        commands = [
            'strip "$binary"',
            'python3 scripts/sign-macos.py "$binary"',
            '"$binary" --version',
            'package tar czf "${archive}"',
            'tar xzf "$archive" -C "$unpacked" "$BINARY_NAME"',
            'python3 scripts/sign-macos.py --verify "$unpacked/$BINARY_NAME"',
        ]
        positions = [job.index(command) for command in commands]
        self.assertEqual(positions, sorted(positions))

    def test_guest_cache_is_shared_and_restored_before_any_cargo_build(self):
        shared = ("rust-toolchain.toml", "scripts/wasm_guest_build.py")
        for action_path, script, sources in (
            (
                JS_GUEST_ACTION,
                "scripts/build-js-guest.py",
                ("workcell/crates/js-guest/**",),
            ),
            (
                SYNTAX_GUEST_ACTION,
                "scripts/build-syntax-guest.py",
                (
                    "workcell/crates/syntax-guest/**",
                    "workcell/crates/syntax-runtime/src/abi.rs",
                ),
            ),
        ):
            with self.subTest(action=action_path.parent.name):
                action = action_path.read_text()
                restore, build_and_save = action.split(
                    "    - shell: bash\n      run: |\n", 1
                )
                self.assertIn(
                    f"uses: actions/cache/restore@{CACHE_ACTION_VERSION}", restore
                )
                self.assertNotIn("restore-keys:", restore)
                self.assertIn(f"python3 {script}", build_and_save)
                for identity in (
                    *shared,
                    script,
                    *sources,
                    action_path.relative_to(WORKFLOWS.parent.parent).as_posix(),
                ):
                    self.assertIn(identity, restore)
                for isolated_key in (
                    "github.ref",
                    "github.sha",
                    "github.job",
                    "runner.temp",
                ):
                    self.assertNotIn(isolated_key, action)
        _, rust = self.workflow("rust")
        _, release = self.workflow("release")
        for job, body in (
            *((job, rust[job]) for job in ("lint", "test", "workcell-native", "build")),
            *((job, rust[job]) for job in ("macos", "windows")),
            ("build-other", release["build-other"]),
        ):
            for use in GUEST_USES:
                with self.subTest(job=job, use=use):
                    self.assertEqual(body.count(use), 1)
                    self.assertLess(
                        body.index("uses: Swatinem/rust-cache@v2"), body.index(use)
                    )
                    compile = re.search(
                        r"(cargo|make) (build|check|clippy|test|-C)", body
                    )
                    if compile is None:
                        self.fail(f"{job} compiles nothing")
                    self.assertLess(body.index(use), compile.start())
        self.assertIn('".github/actions/js-guest/**"', rust["changes"])
        self.assertIn('".github/actions/syntax-guest/**"', rust["changes"])
        self.assertIn('".cargo/config.toml"', rust["changes"])

    def test_native_release_dependency_cache_is_stable_and_survives_failure(self):
        _, release = self.workflow("release")
        cache = release["build-other"].split("uses: Swatinem/rust-cache@v2", 1)[1]
        cache = cache.split("\n      - ", 1)[0]
        self.assertIn("key: release-${{ matrix.target }}", cache)
        self.assertIn("cache-on-failure: true", cache)
        self.assertNotIn("github.ref", cache)

    def test_cache_pairs_preserve_save_conditions_and_release_permissions(self):
        header, release = self.workflow("release")
        self.assertIn("permissions:\n  contents: read\n", header)
        self.assertIn('    tags:\n      - "v*"\n', header)
        self.assertNotIn("pull_request", header)
        self.assertIn(
            "if: github.repository == 'caudra/caudra' && startsWith(github.ref, 'refs/tags/v')",
            release["validate"],
        )
        for job in ("build-linux", "build-other"):
            self.assertNotIn("permissions:", release[job])
        for path in (JS_GUEST_ACTION, SYNTAX_GUEST_ACTION, WORKFLOWS / "release.yml"):
            with self.subTest(path=path):
                text = path.read_text()
                self.assertEqual(
                    re.findall(r"uses: (actions/cache[^\s]*)", text),
                    [
                        f"actions/cache/restore@{CACHE_ACTION_VERSION}",
                        f"actions/cache/save@{CACHE_ACTION_VERSION}",
                    ],
                )
                save = text.split(
                    f"uses: actions/cache/save@{CACHE_ACTION_VERSION}", 1
                )[1]
                condition = "steps.cache.outputs.cache-hit != 'true'"
                if path == WORKFLOWS / "release.yml":
                    condition = (
                        "${{ !cancelled() && steps.cargo-cache.outputs.cache-primary-key != ''"
                        " && steps.cargo-cache.outputs.cache-hit != 'true' }}"
                    )
                self.assertEqual(save.splitlines()[1].strip(), f"if: {condition}")

    def test_release_layout_is_frozen_and_passed_to_all_artifacts(self):
        _, jobs = self.workflow("release")
        self.assertEqual(
            "".join(jobs.values()).count("vars.CAUDRA_EXPANDED_ATTRIBUTION"), 1
        )
        self.assertIn(
            "attribution-layout: ${{ steps.source.outputs.attribution-layout }}",
            jobs["validate"],
        )
        for name in ("create-release", "build-linux", "build-other", "publish"):
            with self.subTest(job=name):
                self.assertIn(
                    "ATTRIBUTION_LAYOUT: ${{ needs.validate.outputs.attribution-layout }}",
                    jobs[name],
                )
                self.assertIn('--layout "$ATTRIBUTION_LAYOUT"', jobs[name])
        self.assertIn("-e ATTRIBUTION_LAYOUT", jobs["build-linux"])
        self.assertNotIn(
            "LICENSE NOTICE.md THIRD_PARTY_LICENSES licenses", "".join(jobs.values())
        )

    def test_release_builds_runtime_smoke_with_the_application_and_executes_it_directly(
        self,
    ):
        _, jobs = self.workflow("release")
        for name in ("build-linux", "build-other"):
            with self.subTest(job=name):
                body = jobs[name]
                self.assertEqual(body.count("cargo build "), 1)
                self.assertIn(
                    "cargo build --locked --release -p caudra -p caudra-workcell "
                    "--features caudra-serve/web-ui "
                    "--bin caudra --bin js-runtime-smoke "
                    "--target ${{ matrix.target }} --timings",
                    body,
                )
                self.assertEqual(body.count("time-command.py smoke-execute "), 1)
                for forbidden in (
                    "cargo test",
                    "cargo nextest",
                    "smoke-build",
                    "test-support",
                ):
                    self.assertNotIn(forbidden, body)
                self.assertEqual(
                    set(re.findall(r"--features (\S+)", body)),
                    {"caudra-serve/web-ui", "web-ui"},
                )
                self.assertIn(
                    "uses: ./.github/actions/web-ui\n        with:\n"
                    '          notices: "true"',
                    body,
                )
                for step in re.split(r"(?m)^      - ", body):
                    if step.startswith("name: Package"):
                        self.assertNotIn("js-runtime-smoke", step)
                        self.assertNotIn("$smoke", step)
                self.assertIn("path: target/cargo-timings/", body)
        self.assertIn(
            "time-command.py smoke-execute "
            "target/${{ matrix.target }}/release/js-runtime-smoke",
            jobs["build-linux"],
        )
        self.assertRegex(
            jobs["build-other"],
            r'if \[\[ "\$\{\{ runner.os \}\}" == "Windows" \]\]; then\n'
            r'            binary="[^"\n]+/caudra.exe"\n'
            r'            smoke="target/\$\{\{ matrix.target \}\}/release/js-runtime-smoke.exe"',
        )
        self.assertIn(
            'smoke="target/${{ matrix.target }}/release/js-runtime-smoke"',
            jobs["build-other"],
        )
        self.assertIn('time-command.py smoke-execute "$smoke"', jobs["build-other"])

    def test_release_binaries_serve_the_embedded_web_ui(self):
        _, jobs = self.workflow("release")
        self.assertIn(
            "python3 scripts/serve-smoke.py target/${{ matrix.target }}/release/caudra\n",
            jobs["build-linux"],
        )
        self.assertIn('python3 scripts/serve-smoke.py "$binary"\n', jobs["build-other"])

    def test_alpine_build_embeds_the_runner_built_guest(self):
        _, jobs = self.workflow("release")
        body = jobs["build-linux"]
        self.assertIn('"$ALPINE_IMAGE" sh -c', body)
        self.assertIn("ALPINE_IMAGE: ${{ steps.alpine.outputs.image }}", body)
        self.assertIn("RUST_TOOLCHAIN: ${{ steps.alpine.outputs.toolchain }}", body)
        for use in GUEST_USES:
            self.assertLess(body.index(use), body.index("Build in Alpine container"))
        for variable, file in (
            ("WORKCELL_JS_GUEST_WASM", "js-guest/js-guest.wasm"),
            ("WORKCELL_SYNTAX_GUEST_WASM", "syntax-guest/syntax-guest.wasm"),
            ("WORKCELL_TYPESCRIPT_JS_GZ", "js-guest/typescript.js.gz"),
        ):
            self.assertIn(f"-e {variable}=/workspace/target/{file}", body)

    def test_alpine_cache_contains_only_downloads_with_compatible_identity(self):
        _, release = self.workflow("release")
        linux = release["build-linux"]
        restore = linux.split(f"uses: actions/cache/restore@{CACHE_ACTION_VERSION}", 1)[
            1
        ]
        restore = restore.split("\n      - ", 1)[0]
        save = linux.split(f"uses: actions/cache/save@{CACHE_ACTION_VERSION}", 1)[1]
        save = save.split("\n      - ", 1)[0]
        for operation in (restore, save):
            self.assertEqual(
                re.findall(r"(?m)^            (.+)$", operation.split("path: |", 1)[1]),
                list(ALPINE_CACHE_PATHS),
            )
        self.assertIn("alpine-cargo-v1-3.24.3-${{ matrix.target }}-", restore)
        self.assertIn("hashFiles('rust-toolchain.toml', '.cargo/config.toml')", restore)
        self.assertIn("hashFiles('Cargo.lock')", restore)
        self.assertNotIn("github.ref", restore)
        self.assertIn("!cancelled()", save)
        self.assertIn("steps.cargo-cache.outputs.cache-hit != 'true'", save)
        self.assertIn('"$RUNNER_TEMP/alpine-cargo:/cargo"', linux)
        self.assertIn("-e CARGO_HOME=/cargo", linux)
        self.assertIn('. "$CARGO_HOME/env"', linux)
        cleanup = linux.split("- name: Restore ownership after Alpine", 1)[1]
        cleanup = cleanup.split("\n      - ", 1)[0]
        self.assertIn("if: always()", cleanup)
        self.assertIn('sudo chown -R "$(id -u):$(id -g)"', cleanup)
        self.assertIn(
            'for directory in target licenses "$RUNNER_TEMP/alpine-cargo"', cleanup
        )
        self.assertLess(
            linux.index("Restore ownership after Alpine"),
            linux.index(f"uses: actions/cache/save@{CACHE_ACTION_VERSION}"),
        )

    @unittest.skipUnless(
        os.name == "posix" and shutil.which("bash"), "Unix and Bash required"
    )
    def test_alpine_preparation_leaves_attribution_output_fresh_and_cleanup_handles_failures(
        self,
    ):
        _, release = self.workflow("release")
        linux = release["build-linux"]
        prepare = linux.split("- name: Prepare Alpine cache directories", 1)[1]
        prepare = prepare.split("\n      - ", 1)[0].split("run: ", 1)[1].strip()
        cleanup = linux.split("- name: Restore ownership after Alpine", 1)[1]
        cleanup = cleanup.split("\n      - ", 1)[0].split("run: |\n", 1)[1]
        cleanup = textwrap.dedent(cleanup)
        for phase in ("before_setup", "before_attribution", "after_attribution"):
            with (
                self.subTest(phase=phase),
                tempfile.TemporaryDirectory(prefix="alpine cache ") as temporary,
            ):
                root = Path(temporary).resolve()
                cache = root / "runner temp" / "alpine-cargo"
                licenses = root / "licenses"
                record = root / "ownership"
                environment = os.environ | {
                    "RUNNER_TEMP": str(cache.parent),
                    "RECORD": str(record),
                }
                expected = []
                if phase != "before_setup":
                    subprocess.run(
                        ["bash", "-euo", "pipefail", "-c", prepare],
                        cwd=root,
                        env=environment,
                        check=True,
                    )
                    self.assertTrue((root / "target").is_dir())
                    self.assertTrue(cache.is_dir())
                    self.assertFalse(licenses.exists())
                    expected = ["target", str(cache)]
                if phase == "after_attribution":
                    licenses.mkdir()
                    (licenses / "manifest.json").write_text("verified bundle")
                    expected.insert(1, "licenses")
                subprocess.run(
                    [
                        "bash",
                        "-euo",
                        "pipefail",
                        "-c",
                        'sudo() { printf "%s\\n" "$4" >> "$RECORD"; }\n' + cleanup,
                    ],
                    cwd=root,
                    env=environment,
                    check=True,
                )
                self.assertEqual(
                    record.read_text().splitlines() if record.exists() else [], expected
                )
                if phase == "after_attribution":
                    self.assertEqual(
                        (licenses / "manifest.json").read_text(), "verified bundle"
                    )
                else:
                    self.assertFalse(licenses.exists())


@unittest.skipUnless(
    os.name == "posix" and shutil.which("bash"), "Unix and Bash required"
)
class NixSmokeTests(unittest.TestCase):
    def test_package_builds_keep_locked_dependency_resolution(self):
        text = (WORKFLOWS.parent.parent / "flake.nix").read_text()
        overrides = re.findall(r'cargoExtraArgs = "([^"]+)";', text)
        self.assertEqual(len(overrides), 3)
        for arguments in overrides:
            self.assertIn("--locked", arguments.split())

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="nix smoke ")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.record = self.root / "environment"
        self.hooks = self.root / "hooks"
        binary = self.root / "out/bin/caudra"
        binary.parent.mkdir(parents=True)
        binary.write_text(
            "#!/bin/sh\n"
            "printf '%s\\n' "
            + " ".join(f'"${name}"' for name in SMOKE_DIRECTORIES)
            + ' "$*" > "$SMOKE_RECORD"\n'
            'printf "%s\\n" "$SMOKE_STDOUT"\n'
            'printf "%s\\n" "$SMOKE_STDERR" >&2\n'
            'exit "$SMOKE_STATUS"\n'
        )
        binary.chmod(0o755)
        self.serve_record = self.root / "serve-smoke"
        serve_smoke = self.root / "scripts/serve-smoke.py"
        serve_smoke.parent.mkdir()
        serve_smoke.write_text(
            "import sys\n"
            "from pathlib import Path\n"
            f"Path({str(self.serve_record)!r}).write_text(sys.argv[1])\n"
        )
        phases = re.findall(
            r"installCheckPhase = ''\n(.*?)\n\s*'';",
            (WORKFLOWS.parent.parent / "flake.nix").read_text(),
            re.DOTALL,
        )
        self.assertEqual(len(phases), 1)
        self.script = (
            'runHook() { printf "%s\\n" "$1" >> "$SMOKE_HOOKS"; }\n' + phases[0]
        )

    def run_smoke(self, stdout, stderr="", status=0):
        self.hooks.unlink(missing_ok=True)
        return subprocess.run(
            ["bash", "-euo", "pipefail", "-c", self.script],
            cwd=self.root,
            env={
                **os.environ,
                **dict.fromkeys(SMOKE_DIRECTORIES, "/homeless-shelter"),
                "TMPDIR": str(self.root),
                "out": str(self.root / "out"),
                "SMOKE_RECORD": str(self.record),
                "SMOKE_HOOKS": str(self.hooks),
                "SMOKE_STDOUT": stdout,
                "SMOKE_STDERR": stderr,
                "SMOKE_STATUS": str(status),
            },
            capture_output=True,
            text=True,
            check=False,
            timeout=30,
        )

    def test_success_uses_private_home_and_xdg_directories(self):
        result = self.run_smoke("file_read\ncode")
        self.assertEqual(result.returncode, 0, result.stderr)
        *directories, arguments = self.record.read_text().splitlines()
        self.assertEqual(len(directories), len(SMOKE_DIRECTORIES))
        for directory in directories:
            path = Path(directory)
            self.assertTrue(path.is_relative_to(self.root))
            self.assertTrue(path.is_dir())
            self.assertEqual(path.stat().st_mode & 0o777, 0o700)
        self.assertEqual(
            arguments, "--model openai/gpt-5.1 tools --enabled-only --names"
        )
        self.assertEqual(
            self.serve_record.read_text(), str(self.root / "out/bin/caudra")
        )
        self.assertEqual(
            self.hooks.read_text().splitlines(), ["preInstallCheck", "postInstallCheck"]
        )

    def test_missing_code_tool_and_command_failures_report_captured_output(self):
        for stdout, stderr, status in (
            ("file_read", "", 0),
            ("code_map", "", 0),
            ("code", SMOKE_STARTUP_ERROR, 7),
        ):
            with self.subTest(stdout=stdout, stderr=stderr, status=status):
                result = self.run_smoke(stdout, stderr, status)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(stdout, result.stderr)
                if stderr:
                    self.assertIn(stderr, result.stderr)
                self.assertEqual(
                    self.hooks.read_text().splitlines(), ["preInstallCheck"]
                )


if __name__ == "__main__":
    unittest.main()
