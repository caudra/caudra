import copy
import importlib.util
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "build_attribution", Path(__file__).with_name("build-attribution.py")
)
assert SPEC is not None and SPEC.loader is not None
attribution = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(attribution)
MIT = """MIT License
Copyright (c) Fixture authors
Permission is hereby granted, free of charge, to any person obtaining a copy
THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND.
"""
MPL = "Mozilla Public License Version 2.0\n3.1. Distribution of Source Form\n10. Versions of the License\n"
RUNTIME_REPORT = b'<html><title>Copyright notices for The Rust Standard Library</title><a href="licenses/MIT.txt">MIT</a></html>\n'
RUNTIME_VERSION = "1.100.1"
RUNTIME_COMMIT = "20ddd01716a87c0fcf06ae4752d85a4abc15bcdf"
RUNTIME_REQUIRED_LICENSES = (
    "licenses/Apache-2.0.txt",
    "licenses/BSD-2-Clause.txt",
    "licenses/LLVM-exception.txt",
    "licenses/MIT.txt",
    "licenses/Unicode-3.0.txt",
)
# In-tree exception entries from Rust 1.100.1 COPYRIGHT-library.html, lines 66-73/108-118/179-186.
RUNTIME_UNLINKED_EXCEPTIONS = b"""<p>
<b>File/Directory:</b> <code>library/core/src/unicode</code>
</p>
<p><b>License:</b> Unicode-3.0</p>
<p><b>Copyright:</b> 1991-2024 Unicode, Inc</p>
<p>
<b>File/Directory:</b>
</p>
<p><b>License:</b> Apache-2.0 WITH LLVM-exception AND (Apache-2.0 OR MIT)</p>
<p><b>Copyright:</b> 2003-2019 University of Illinois at Urbana-Champaign</p>
<p><b>Copyright:</b> The Rust Project Developers (see https://thanks.rust-lang.org)</p>
<p>
<b>File/Directory:</b> <code>library/std/src/sys/sync/mutex/fuchsia.rs</code>
</p>
<p><b>License:</b> BSD-2-Clause AND (Apache-2.0 OR MIT)</p>
<p><b>Copyright:</b> 2016 The Fuchsia Authors</p>
<p><b>Copyright:</b> The Rust Project Developers (see https://thanks.rust-lang.org)</p>
"""
NON_ASCII_TEXT = "café-描"
INVALID_UTF8 = b"\xff"
COMPACT_FILES = {
    "LICENSE",
    "NOTICE",
    "THIRD_PARTY_NOTICES.txt",
    "ATTRIBUTION.txt",
    "manifest.json",
    "attribution.tar.gz",
}
NATIVE_NOTICE = b"/* Copyright Native authors\r\nSPDX-License-Identifier: MPL-2.0 */"
NATIVE_DUAL_EXPRESSION = "GPL-2.0+ or MIT"
NATIVE_DUAL_NOTICE = b"/*\n * SPDX-License-Identifier: GPL-2.0+ or MIT\n */\n"
NATIVE_DUAL_PATH = "test/hello.c"
SOURCE_BYTES = b"// corresponding source\n\x00\xff"


def captured_output(data, **kwargs):
    return subprocess.run(
        [
            sys.executable,
            "-c",
            "import sys; sys.stdout.buffer.write(bytes.fromhex(sys.argv[1]))",
            data.hex(),
        ],
        stdout=subprocess.PIPE,
        check=True,
        **kwargs,
    ).stdout


class AttributionTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        runtime = patch.object(
            attribution,
            "discover_rust_runtime",
            return_value={
                "release": RUNTIME_VERSION,
                "commit_hash": RUNTIME_COMMIT,
                "host": "fixture-host",
                "files": {
                    "COPYRIGHT-library.html": RUNTIME_REPORT,
                    "licenses/MIT.txt": MIT.encode(),
                },
            },
        )
        runtime.start()
        self.addCleanup(runtime.stop)

    def package(self, name="dependency", license="MIT"):
        root = self.root / name
        root.mkdir()
        (root / "Cargo.toml").write_text('[package]\nname = "' + name + '"\n')
        return {
            "id": name,
            "name": name,
            "version": "1.0.0",
            "license": license,
            "license_file": None,
            "manifest_path": str(root / "Cargo.toml"),
            "source": "registry+https://github.com/rust-lang/crates.io-index",
        }

    def test_metadata_and_tree_are_locked_and_target_filtered(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text("")
        metadata = {
            "packages": [
                {
                    "id": "guest",
                    "name": "workcell-js-guest",
                    "version": "1.0.0",
                    "manifest_path": str(manifest),
                    "source": None,
                }
            ],
            "resolve": {"nodes": [{"id": "guest", "deps": []}]},
            "workspace_root": str(self.root),
        }
        inherited = {
            "CARGO_TERM_COLOR": "always",
            "RUSTFLAGS": "--cfg attribution_fixture",
            "CARGO_PROFILE_RELEASE_STRIP": "none",
        }
        with (
            patch.dict(os.environ, inherited),
            patch.object(
                attribution.subprocess,
                "check_output",
                side_effect=[
                    json.dumps(metadata),
                    "0workcell-js-guest v1.0.0 (" + str(self.root) + ")\n",
                    "workcell-js-guest v1.0.0 (" + str(self.root) + ")\n",
                ],
            ) as run,
        ):
            attribution.load_graph(
                manifest, "workcell-js-guest", "aarch64-apple-darwin"
            )
            for key, value in inherited.items():
                self.assertEqual(os.environ[key], value)
        commands = [c.args[0] for c in run.call_args_list]
        for command in commands:
            self.assertIn("--locked", command)
            self.assertIn("--offline", command)
            self.assertNotIn("--no-default-features", command)
            self.assertIn("aarch64-apple-darwin", command)
        self.assertIn("--filter-platform", commands[0])
        self.assertIn("normal,build", commands[1])
        self.assertIn("normal,build,no-proc-macro", commands[2])
        self.assertEqual(
            [call.kwargs["cwd"] for call in run.call_args_list], [manifest.parent] * 3
        )
        for call in run.call_args_list:
            for key, value in (inherited | {"CARGO_TERM_COLOR": "never"}).items():
                self.assertEqual(call.kwargs["env"][key], value)
            self.assertEqual(
                call.kwargs["env"]["RUSTUP_TOOLCHAIN"],
                os.environ.get("RUSTUP_TOOLCHAIN", RUNTIME_VERSION),
            )

    def test_cargo_streams_decode_strict_utf8_under_windows_locale(self):
        package = self.package("fixture")
        package.update(source=None, description=NON_ASCII_TEXT)
        manifest = self.root / NON_ASCII_TEXT / "Cargo.toml"
        Path(package["manifest_path"]).parent.rename(manifest.parent)
        package["manifest_path"] = str(manifest)
        metadata = {"packages": [package], "workspace_root": str(manifest.parent)}
        row = f"fixture v1.0.0 ({manifest.parent})\n"
        streams = [
            json.dumps(metadata, ensure_ascii=False).encode("utf-8"),
            ("0" + row).encode("utf-8"),
            row.encode("utf-8"),
        ]
        for invalid_stream in (None, 0, 1, 2):
            outputs = iter(
                INVALID_UTF8 if index == invalid_stream else data
                for index, data in enumerate(streams)
            )
            with (
                self.subTest(invalid_stream=invalid_stream),
                patch.object(subprocess, "_text_encoding", return_value="cp1252"),
                patch.object(
                    attribution.subprocess,
                    "check_output",
                    side_effect=lambda command, outputs=outputs, **kwargs: (
                        captured_output(next(outputs), **kwargs)
                    ),
                ),
            ):
                if invalid_stream is not None:
                    with self.assertRaises(UnicodeDecodeError):
                        attribution.load_graph(manifest, "fixture", "fixture-target")
                else:
                    result = attribution.load_graph(
                        manifest, "fixture", "fixture-target"
                    )
                    self.assertEqual(
                        result["selected"][0]["description"], NON_ASCII_TEXT
                    )
                    self.assertEqual(
                        result["selected"][0]["manifest_path"], str(manifest)
                    )
                    self.assertEqual(result["runtime_ids"], [package["id"]])

    def test_policy_requires_actual_license_text(self):
        with self.assertRaisesRegex(attribution.AttributionError, "evidence"):
            attribution.choose_license("MIT", "MIT")
        self.assertEqual(attribution.choose_license("MIT OR MPL-2.0", MIT), ["MIT"])

    def binary_scope_fixture(self):
        names = [
            "consumer",
            "get-size2",
            "get-size-derive2",
            "attribute-derive",
            "attribute-derive-macro",
            "quote-use",
            "quote-use-macros",
        ]
        packages = [self.package(name) for name in names]
        pins = {}
        for index, package in enumerate(packages):
            macro = package["name"] in {
                "get-size-derive2",
                "attribute-derive-macro",
                "quote-use-macros",
            }
            package["targets"] = [{"kind": ["proc-macro" if macro else "lib"]}]
            root = Path(package["manifest_path"]).parent
            (root / "src").mkdir()
            (root / "src/lib.rs").write_text(
                "excluded-source-sentinel"
                if package["name"].startswith("quote-use")
                else "reviewed template"
            )
            if not package["name"].startswith("quote-use"):
                (root / "LICENSE").write_text(MIT)
            pins[package["name"]] = {
                "version": package["version"],
                "source": package["source"],
                "checksum": str(index) * 64,
                "declared_license": "MIT",
                "proc_macro": macro,
                "reviewed_files": {
                    "src/lib.rs": attribution.digest((root / "src/lib.rs").read_bytes())
                },
                "incoming": [names[index - 1]] if index else [],
            }
        review = {
            "id": "fixture-review",
            "scope": "binary-artifact",
            "reason": "Reviewed host parser only; legal text unresolved.",
            "evidence": ["fixture template review"],
            "excluded_packages": ["quote-use", "quote-use-macros"],
            "chain": {name: pins[name] for name in names[1:]},
            "consumer_profiles": {"consumer": {"consumer": pins["consumer"]}},
        }
        graph = {
            "workspace_root": str(self.root),
            "artifact_root": packages[0],
            "selected": packages,
            "dependency_edges": [
                [names[index - 1], name] for index, name in enumerate(names) if index
            ],
            "runtime_ids": names[:2],
        }
        locked = {
            "package": [
                {
                    "name": p["name"],
                    "version": p["version"],
                    "source": p["source"],
                    "checksum": pins[p["name"]]["checksum"],
                }
                for p in packages
            ]
        }
        return graph, locked, {"binary_scope_review": review}

    def test_binary_scope_exclusion_is_exact_and_retains_inventory(self):
        graph, locked, policy = self.binary_scope_fixture()
        exclusions = attribution.binary_exclusions(
            graph, locked, policy, "binary-artifact"
        )
        self.assertEqual(set(exclusions), {"quote-use", "quote-use-macros"})
        self.assertEqual(len(graph["selected"]), 7)
        for distribution in ("source", "build-cache"):
            with (
                self.subTest(distribution=distribution),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.binary_exclusions(graph, locked, policy, distribution)

    def test_binary_scope_exclusion_refuses_changed_identity_reach_or_consumer(self):
        graph, locked, policy = self.binary_scope_fixture()
        for change in (
            "version",
            "source",
            "checksum",
            "runtime",
            "consumer_checksum",
            "consumer_version",
            "consumer_source",
            "consumer_edge",
            "macro_consumer",
            "macro_boundary",
            "source_bytes",
        ):
            altered, lock = copy.deepcopy(graph), copy.deepcopy(locked)
            if change in {"version", "source"}:
                altered["selected"][-1][change] = "changed"
            elif change == "checksum":
                lock["package"][-1]["checksum"] = "changed"
            elif change == "runtime":
                altered["runtime_ids"].append("quote-use")
            elif change == "consumer_checksum":
                lock["package"][2]["checksum"] = "changed"
            elif change == "consumer_version":
                altered["selected"][2]["version"] = "changed"
            elif change == "consumer_source":
                altered["selected"][2]["source"] = "changed"
            elif change == "consumer_edge":
                altered["dependency_edges"].append(
                    ["consumer", "attribute-derive-macro"]
                )
            elif change == "macro_consumer":
                consumer = copy.deepcopy(altered["selected"][2])
                consumer.update(id="another-macro", name="another-macro")
                altered["selected"].append(consumer)
                altered["dependency_edges"].append(
                    ["another-macro", "attribute-derive-macro"]
                )
            elif change == "macro_boundary":
                altered["selected"][2]["targets"] = [{"kind": ["lib"]}]
            else:
                (self.root / "attribute-derive-macro/src/lib.rs").write_text("changed")
            with (
                self.subTest(change=change),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.binary_exclusions(altered, lock, policy, "binary-artifact")

    def test_binary_scope_exclusions_are_visible_without_shipping_excluded_files(self):
        graph, locked, policy = self.binary_scope_fixture()
        (self.root / "LICENSE").write_text(MIT)
        (self.root / "NOTICE").write_text("fixture root notice")
        (self.root / "THIRD_PARTY_LICENSES").mkdir()
        (self.root / "Cargo.lock").write_text(
            "version = 4\n"
            + "".join(
                "\n[[package]]\n"
                + "".join(f"{key} = {json.dumps(value)}\n" for key, value in p.items())
                for p in locked["package"]
            )
        )
        output = self.root / "bundle"
        output.mkdir()
        manifest = attribution.write_bundle(
            output, self.root, [("artifact", graph)], "fixture-target", policy
        )
        self.assertEqual(len(manifest["packages"]), 7)
        self.assertEqual(len(manifest["graphs"][0]["packages"]), 7)
        self.assertEqual(len(manifest["graphs"][0]["binary_scope_exclusions"]), 2)
        self.assertFalse((output / "sources").exists())
        excluded = [
            p
            for p in manifest["packages"]
            if p.get("distribution_status") == "binary-scope-excluded"
        ]
        self.assertEqual(
            {p["name"] for p in excluded}, {"quote-use", "quote-use-macros"}
        )
        for package in excluded:
            self.assertEqual(package["declared_license"], "MIT")
            self.assertEqual(package["license_text_status"], "unresolved")
            self.assertEqual(package["selected_license"], [])
            self.assertFalse((output / "packages" / package["id"]).exists())
            self.assertNotIn("source_archive", package)
        human = (output / "ATTRIBUTION.txt").read_text()
        self.assertIn("BINARY-ARTIFACT SCOPE EXCLUSION", human)
        self.assertIn("unresolved", human)
        self.assertIn("fixture template review", human)
        for path in output.rglob("*"):
            if path.is_file():
                self.assertNotIn(b"excluded-source-sentinel", path.read_bytes())

        second_graph = copy.deepcopy(graph)
        second_graph["runtime_ids"].append("quote-use")
        rejected = self.root / "rejected"
        rejected.mkdir()
        with self.assertRaisesRegex(attribution.AttributionError, "runtime reachable"):
            attribution.write_bundle(
                rejected,
                self.root,
                [("artifact", graph), ("second", second_graph)],
                "fixture-target",
                policy,
            )

    def binary_scope_variants_fixture(self):
        old_graph, old_lock, policy = self.binary_scope_fixture()
        graph, locked = copy.deepcopy(old_graph), copy.deepcopy(old_lock)
        review = policy["binary_scope_review"]
        variant = {
            "chain": copy.deepcopy(review["chain"]),
            "attributed_packages": list(review["excluded_packages"]),
        }
        review["chain_variants"] = [variant]
        for package, lock in zip(graph["selected"][1:], locked["package"][1:]):
            pin = variant["chain"][package["name"]]
            package["version"] = lock["version"] = pin["version"] = "2.0.0"
            lock["checksum"] = pin["checksum"] = "a" * 64
            old_root = Path(package["manifest_path"]).parent
            root = old_root.with_name(old_root.name + "-updated")
            shutil.copytree(old_root, root)
            package["manifest_path"] = str(root / "Cargo.toml")
            (root / "LICENSE").write_text(MIT)
            pin["reviewed_files"]["LICENSE"] = attribution.digest(MIT.encode())
        return old_graph, old_lock, graph, locked, policy

    def test_binary_scope_variants_keep_old_exclusions_and_attribute_new_licenses(self):
        old_graph, old_lock, graph, locked, policy = (
            self.binary_scope_variants_fixture()
        )
        self.assertEqual(
            set(
                attribution.binary_exclusions(
                    old_graph, old_lock, policy, "binary-artifact"
                )
            ),
            {"quote-use", "quote-use-macros"},
        )
        self.assertEqual(
            attribution.binary_exclusions(graph, locked, policy, "binary-artifact"), {}
        )
        for package in graph["selected"][-2:]:
            notices, expression, selected = attribution.package_licenses(
                package, self.root, policy
            )
            self.assertEqual(expression, "MIT")
            self.assertEqual(selected, ["MIT"])
            self.assertEqual([name for _, name in notices], ["LICENSE"])
        for distribution in ("source", "build-cache"):
            with (
                self.subTest(distribution=distribution),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.binary_exclusions(graph, locked, policy, distribution)

    def test_binary_scope_variants_reject_drift_mixing_and_ambiguity(self):
        _, _, graph, locked, policy = self.binary_scope_variants_fixture()
        for change in (
            "version",
            "source",
            "checksum",
            "license",
            "macro_boundary",
            "runtime",
            "incoming",
            "consumer",
            "mixed",
            "duplicate",
            "incomplete",
            "extra",
            "source_bytes",
            "license_bytes",
        ):
            altered, lock, rules = (
                copy.deepcopy(graph),
                copy.deepcopy(locked),
                copy.deepcopy(policy),
            )
            variant = rules["binary_scope_review"]["chain_variants"][0]
            if change in {"version", "source", "license"}:
                altered["selected"][-1][change] = "changed"
            elif change == "checksum":
                lock["package"][-1]["checksum"] = "changed"
            elif change == "macro_boundary":
                altered["selected"][2]["targets"] = [{"kind": ["lib"]}]
            elif change == "runtime":
                altered["runtime_ids"].append("quote-use")
            elif change == "incoming":
                altered["dependency_edges"].append(["consumer", "quote-use"])
            elif change == "consumer":
                lock["package"][0]["checksum"] = "changed"
            elif change == "mixed":
                altered["selected"][-1]["version"] = "1.0.0"
                lock["package"][-1]["version"] = "1.0.0"
                lock["package"][-1]["checksum"] = "6" * 64
            elif change == "duplicate":
                rules["binary_scope_review"]["chain_variants"].append(
                    copy.deepcopy(variant)
                )
            elif change == "incomplete":
                variant["chain"].pop("get-size2")
            elif change == "extra":
                variant["attributed_packages"].append("consumer")
            else:
                path = "LICENSE" if change == "license_bytes" else "src/lib.rs"
                variant["chain"]["quote-use"]["reviewed_files"][path] = "changed"
            with (
                self.subTest(change=change),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.binary_exclusions(altered, lock, rules, "binary-artifact")

    def test_binary_scope_variant_bundle_preserves_both_independent_graphs(self):
        old_graph, old_lock, graph, locked, policy = (
            self.binary_scope_variants_fixture()
        )
        (self.root / "LICENSE").write_text(MIT)
        (self.root / "NOTICE").write_text("fixture root notice")
        (self.root / "THIRD_PARTY_LICENSES").mkdir()
        updated = self.root / "updated-workspace"
        updated.mkdir()
        graph["workspace_root"] = str(updated)
        for workspace, lock in ((self.root, old_lock), (updated, locked)):
            (workspace / "Cargo.lock").write_text(
                "version = 4\n"
                + "".join(
                    "\n[[package]]\n"
                    + "".join(
                        f"{key} = {json.dumps(value)}\n"
                        for key, value in package.items()
                    )
                    for package in lock["package"]
                )
            )
        output = self.root / "bundle"
        output.mkdir()
        manifest = attribution.write_bundle(
            output,
            self.root,
            [("artifact", graph), ("guest", old_graph)],
            "fixture-target",
            policy,
        )
        self.assertEqual(manifest["graphs"][0]["binary_scope_exclusions"], [])
        self.assertEqual(len(manifest["graphs"][1]["binary_scope_exclusions"]), 2)
        for package in manifest["packages"]:
            if not package["name"].startswith("quote-use"):
                continue
            if package["version"] == "1.0.0":
                self.assertEqual(package["license_text_status"], "unresolved")
                self.assertEqual(package["notices"], [])
            else:
                self.assertEqual(package["selected_license"], ["MIT"])
                self.assertEqual(len(package["notices"]), 1)
                self.assertEqual((output / package["notices"][0]).read_text(), MIT)
        package = graph["selected"][-1]
        (Path(package["manifest_path"]).parent / "LICENSE").unlink()
        with self.assertRaises(attribution.AttributionError):
            attribution.package_licenses(package, self.root, policy)

    def test_unknown_spdx_is_not_hidden_by_or(self):
        for expression in (
            "MIT OR LicenseRef-Unknown",
            "GPL-3.0-only",
            "MIT garbage",
            "",
        ):
            with (
                self.subTest(expression=expression),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.choose_license(expression, MIT)

    def test_and_requires_both_licenses(self):
        with self.assertRaisesRegex(attribution.AttributionError, "evidence"):
            attribution.choose_license("MIT AND MPL-2.0", MIT)
        self.assertEqual(
            attribution.choose_license("MIT AND MPL-2.0", MIT + MPL), ["MIT", "MPL-2.0"]
        )

    def test_recursively_collects_subcomponent_notices(self):
        package = self.package()
        root = Path(package["manifest_path"]).parent
        (root / "LICENSE").write_text(MIT)
        (root / "native").mkdir()
        (root / "native" / "NOTICE.txt").write_text("Native attribution")
        self.assertEqual(
            [str(p.relative_to(root)) for p in attribution.license_files(root)],
            ["LICENSE", "native/NOTICE.txt"],
        )

    def test_missing_license_refuses(self):
        package = self.package()
        with self.assertRaisesRegex(attribution.AttributionError, "license"):
            attribution.package_licenses(package, self.root, {})

    def npm_package(self, directory, name, version, license=MIT, **fields):
        directory.mkdir(parents=True)
        (directory / "package.json").write_text(
            json.dumps({"name": name, "version": version, "license": "MIT", **fields})
        )
        if license is not None:
            (directory / "LICENSE").write_text(license)

    def web_fixture(self):
        web = self.root / "web"
        modules = web / "node_modules"
        self.npm_package(web, "app", "1.0.0", license=None, dependencies={"lib": "^1"})
        self.npm_package(
            modules / "lib",
            "lib",
            "1.0.0",
            dependencies={"helper": "^2"},
            optionalDependencies={"absent": "^1"},
            peerDependencies={"peer": "^1"},
        )
        self.npm_package(modules / "lib/node_modules/helper", "helper", "2.0.0")
        self.npm_package(modules / "helper", "helper", "1.0.0")
        self.npm_package(modules / "peer", "peer", "1.0.0")
        self.npm_package(
            modules / "bundler", "bundler", "3.0.0", dependencies={"compiler": "^1"}
        )
        self.npm_package(modules / "compiler", "compiler", "1.0.0")
        (web / "bun.lock").write_text(
            " ".join(
                f'"{p}"'
                for p in (
                    "lib@1.0.0",
                    "helper@2.0.0",
                    "helper@1.0.0",
                    "peer@1.0.0",
                    "bundler@3.0.0",
                    "compiler@1.0.0",
                )
            )
        )
        return {"web_ui": {"root": "web", "bundled_tools": {"bundler": "fixture"}}}

    def test_web_graph_is_the_dependency_closure_and_bundled_tools_alone(self):
        policy = self.web_fixture()
        web = attribution.load_web_graph(self.root, policy)
        self.assertEqual(
            [(p["name"], p["version"]) for p in web["packages"]],
            [("bundler", "3.0.0"), ("helper", "2.0.0"), ("lib", "1.0.0")],
        )
        output = self.root / "bundle"
        manifest = {"files": [], "graphs": [], "packages": []}
        self.assertEqual(
            attribution.include_web_ui(output, self.root, web, manifest, policy), []
        )
        self.assertEqual(manifest["graphs"][0]["name"], "web-ui")
        self.assertEqual(
            {p["selected_license"][0] for p in manifest["packages"]}, {"MIT"}
        )

    def test_web_graph_refuses_unlocked_and_unlicensed_packages(self):
        policy = self.web_fixture()
        (self.root / "web/node_modules/bundler/LICENSE").unlink()
        web = attribution.load_web_graph(self.root, policy)
        errors = attribution.include_web_ui(
            self.root / "bundle",
            self.root,
            web,
            {"files": [], "graphs": [], "packages": []},
            policy,
        )
        self.assertEqual(errors, ["web-ui: bundler@3.0.0: Missing license texts"])
        (self.root / "web/bun.lock").write_text('"lib@1.0.0"')
        with self.assertRaisesRegex(attribution.AttributionError, "bun.lock"):
            attribution.load_web_graph(self.root, policy)

    def web_errors(self, policy):
        web = attribution.load_web_graph(self.root, policy)
        manifest = {"files": [], "graphs": [], "packages": []}
        errors = attribution.include_web_ui(
            self.root / "bundle", self.root, web, manifest, policy
        )
        return errors, {p["name"]: p for p in manifest["packages"]}

    def test_web_supplement_expression_replaces_the_declared_license(self):
        policy = self.web_fixture()
        (
            self.root / "web/node_modules/lib/node_modules/helper/package.json"
        ).write_text(
            json.dumps({"name": "helper", "version": "2.0.0", "license": "mit"})
        )
        errors, _ = self.web_errors(policy)
        self.assertEqual(errors, ["web-ui: helper@2.0.0: Unreviewed SPDX license: mit"])
        policy["packages"] = {"helper@2.0.0": {"expression": "MIT"}}
        errors, packages = self.web_errors(policy)
        self.assertEqual(errors, [])
        self.assertEqual(packages["helper"]["declared_license"], "mit")
        self.assertEqual(packages["helper"]["reviewed_expression"], "MIT")

    def test_web_license_review_accepts_only_the_pinned_text(self):
        policy = self.web_fixture()
        lib = self.root / "web/node_modules/lib"
        text = b"Eclipse Public License - v 2.0\n"
        (lib / "LICENSE").write_bytes(text)
        manifest = json.loads((lib / "package.json").read_text())
        (lib / "package.json").write_text(
            json.dumps({**manifest, "license": "EPL-2.0"})
        )
        errors, _ = self.web_errors(policy)
        self.assertEqual(
            errors, ["web-ui: lib@1.0.0: Unreviewed SPDX license: EPL-2.0"]
        )
        review = {
            "license": "EPL-2.0",
            "path": "LICENSE",
            "sha256": attribution.digest(text),
        }
        policy["web_ui"]["license_reviews"] = {"lib@1.0.0": review}
        errors, packages = self.web_errors(policy)
        self.assertEqual(errors, [])
        self.assertEqual(packages["lib"]["selected_license"], ["EPL-2.0"])
        (lib / "LICENSE").write_bytes(text + b"changed\n")
        errors, _ = self.web_errors(policy)
        self.assertEqual(
            errors, ["web-ui: lib@1.0.0: Reviewed license text changed: LICENSE"]
        )

    def test_web_graph_skips_node_only_packages_reached_as_optional(self):
        policy = self.web_fixture()
        modules = self.root / "web/node_modules"
        self.npm_package(modules / "absent", "absent", "1.0.0", license=None)
        (self.root / "web/bun.lock").write_text(
            (self.root / "web/bun.lock").read_text() + ' "absent@1.0.0"'
        )

        def names():
            graph = attribution.load_web_graph(self.root, policy)
            return [p["name"] for p in graph["packages"]]

        self.assertIn("absent", names())
        policy["web_ui"]["node_only"] = {"absent": "fixture"}
        self.assertNotIn("absent", names())
        manifest = json.loads((modules / "helper/package.json").read_text())
        (modules / "lib/node_modules/helper/package.json").write_text(
            json.dumps(
                {**manifest, "version": "2.0.0", "dependencies": {"absent": "^1"}}
            )
        )
        self.assertIn("absent", names())

    def test_symlink_and_parent_escape_refused(self):
        outside = self.root / "secret"
        outside.write_text(MIT)
        package = self.package()
        root = Path(package["manifest_path"]).parent
        (root / "LICENSE").symlink_to(outside)
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.license_files(root)
        with self.assertRaises(attribution.AttributionError):
            attribution.safe_relative("../secret")
        with self.assertRaises(attribution.AttributionError):
            attribution.safe_relative("/secret")

    def test_reviewed_notice_link_skipped_and_other_links_refused(self):
        outside = self.root / "secret"
        outside.write_text(MIT)
        package = self.package()
        root = Path(package["manifest_path"]).parent
        (root / "LICENSE").symlink_to(outside)
        (root / "COPYING").write_text(MIT)
        linked = frozenset({"LICENSE"})
        self.assertEqual(
            attribution.license_files(root, linked=linked), [root / "COPYING"]
        )
        (root / "NOTICE").symlink_to(outside)
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.license_files(root, linked=linked)

    def test_reviewed_notice_link_matches_its_path_and_a_file_only(self):
        outside = self.root / "secret"
        outside.write_text(MIT)
        package = self.package()
        root = Path(package["manifest_path"]).parent
        nested = root / "vendored"
        nested.mkdir()
        (nested / "LICENSE").symlink_to(outside)
        linked = frozenset({"LICENSE"})
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.license_files(root, linked=linked)
        (nested / "LICENSE").unlink()
        (root / "LICENSE").symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.license_files(root, linked=linked)

    def test_source_archive_exact_contents_and_determinism(self):
        source = self.root / "source"
        source.mkdir()
        (source / "LICENSE").write_text(MPL)
        (source / "src").mkdir()
        (source / "src" / "lib.rs").write_bytes(b"// copyright\n\x00\xff")
        one, two = self.root / "one.tar.gz", self.root / "two.tar.gz"
        attribution.source_archive(source, one)
        (source / "src" / "lib.rs").touch()
        attribution.source_archive(source, two)
        self.assertEqual(one.read_bytes(), two.read_bytes())
        with tarfile.open(one) as archive:
            self.assertEqual(archive.getnames(), ["LICENSE", "src/lib.rs"])
            for member in archive:
                extracted = archive.extractfile(member)
                assert extracted is not None
                self.assertEqual(extracted.read(), (source / member.name).read_bytes())
                self.assertEqual(member.mtime, 0)
                self.assertEqual(member.uid, 0)

    def test_source_archive_refuses_symlink(self):
        source = self.root / "source"
        source.mkdir()
        (source / "escape").symlink_to(self.root)
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.source_archive(source, self.root / "source.tar.gz")

    def test_missing_source_directory_is_not_an_empty_archive(self):
        with self.assertRaisesRegex(attribution.AttributionError, "directory"):
            attribution.source_archive(
                self.root / "missing", self.root / "source.tar.gz"
            )

    def test_source_archive_refuses_own_output_and_preserves_target_named_source(self):
        source = self.root / "source"
        (source / "target").mkdir(parents=True)
        (source / "target" / "lib.rs").write_text("source, not a build cache")
        with self.assertRaises(attribution.AttributionError):
            attribution.source_archive(source, source / "output.tar.gz")
        output = self.root / "source.tar.gz"
        attribution.source_archive(source, output)
        with tarfile.open(output) as archive:
            self.assertEqual(archive.getnames(), ["target/lib.rs"])

    def test_native_comment_notices_preserved_without_code(self):
        source = self.root / "native.c"
        header = b"/* Copyright Native authors\nPermission is hereby granted... */"
        source.write_bytes(
            header + b"\nint value = 42;\n// Licensed under ISC\n// full notice\n"
        )
        notices = dict(attribution.native_notices(self.root))
        self.assertIn(header, notices["native.c"])
        self.assertIn(b"// full notice", notices["native.c"])
        self.assertNotIn(b"int value", notices["native.c"])

    def test_unknown_native_spdx_is_refused(self):
        with self.assertRaisesRegex(attribution.AttributionError, "Unreviewed"):
            attribution.validate_native_licenses(
                b"/* SPDX-License-Identifier: LicenseRef-Unknown */", MIT
            )
        attribution.validate_native_licenses(b"// SPDX-License-Identifier: MIT\n", MIT)
        self.assertEqual(
            attribution.validate_native_licenses(
                b"// SPDX-License-Identifier: MPL-2.0\n", MPL
            ),
            ["MPL-2.0"],
        )
        with self.assertRaisesRegex(attribution.AttributionError, "evidence"):
            attribution.choose_license(
                "MPL-2.0",
                "This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0",
            )

    def native_review_fixture(self):
        package = self.package("native-reviewed")
        package["checksum"] = "1" * 64
        root = Path(package["manifest_path"]).parent
        (root / "test").mkdir()
        source = NATIVE_DUAL_NOTICE + b'int fixture;\nMODULE_LICENSE("Dual MIT/GPL");\n'
        (root / NATIVE_DUAL_PATH).write_bytes(source)
        (root / "LICENSE").write_text(MIT)
        evidence = self.root / "THIRD_PARTY_LICENSES" / "hello.c"
        evidence.parent.mkdir()
        evidence.write_bytes(source)
        review = {
            "source": package["source"],
            "checksum": package["checksum"],
            "declared_license": "MIT",
            "reviewed_files": {
                path: attribution.digest((root / path).read_bytes())
                for path in ("Cargo.toml", "LICENSE", NATIVE_DUAL_PATH)
            },
            "evidence_files": {
                "THIRD_PARTY_LICENSES/hello.c": attribution.digest(source)
            },
            "notices": {
                NATIVE_DUAL_PATH: {
                    "notice_sha256": attribution.digest(NATIVE_DUAL_NOTICE),
                    "declared_expression": NATIVE_DUAL_EXPRESSION,
                    "selected_license": "MIT",
                }
            },
        }
        return package, {"native_license_reviews": {"native-reviewed@1.0.0": review}}

    def test_native_review_identity_and_source_are_exact(self):
        package, policy = self.native_review_fixture()
        root = Path(package["manifest_path"]).parent
        review = policy["native_license_reviews"]["native-reviewed@1.0.0"]
        originals = {
            root / path: (root / path).read_bytes() for path in review["reviewed_files"]
        } | {
            self.root / path: (self.root / path).read_bytes()
            for path in review["evidence_files"]
        }
        for change in (
            "name",
            "version",
            "source",
            "checksum",
            "license",
            "missing_checksum",
            "Cargo.toml",
            "LICENSE",
            NATIVE_DUAL_PATH,
            "missing_source",
            "THIRD_PARTY_LICENSES/hello.c",
            "unpinned_path",
        ):
            for path, data in originals.items():
                path.write_bytes(data)
            altered, rules = copy.deepcopy(package), copy.deepcopy(policy)
            if change in {"name", "version", "source", "checksum", "license"}:
                altered[change] = "changed"
            elif change == "missing_checksum":
                altered.pop("checksum")
            elif change == "missing_source":
                (root / NATIVE_DUAL_PATH).unlink()
            elif change == "unpinned_path":
                rules["native_license_reviews"]["native-reviewed@1.0.0"][
                    "reviewed_files"
                ].pop(NATIVE_DUAL_PATH)
            else:
                path = (
                    self.root if change.startswith("THIRD_PARTY_LICENSES") else root
                ) / change
                path.write_bytes(path.read_bytes() + b"changed")
            with (
                self.subTest(change=change),
                self.assertRaises(attribution.AttributionError),
            ):
                notices = attribution.reviewed_native_licenses(
                    altered, self.root, rules
                )
                attribution.validate_native_licenses(
                    NATIVE_DUAL_NOTICE, MIT, notices.get(NATIVE_DUAL_PATH)
                )

    def test_native_review_notice_expression_and_alternative_are_exact(self):
        package, policy = self.native_review_fixture()
        review = attribution.reviewed_native_licenses(package, self.root, policy)[
            NATIVE_DUAL_PATH
        ]
        self.assertEqual(
            attribution.validate_native_licenses(NATIVE_DUAL_NOTICE, MIT, review),
            ["MIT"],
        )
        for change in (
            "notice",
            "digest",
            "expression",
            "selection",
            "missing_terms",
            "extra_expression",
        ):
            text, evidence, altered = NATIVE_DUAL_NOTICE, MIT, copy.deepcopy(review)
            if change == "notice":
                text += b"/* additional copyright */\n"
            elif change == "digest":
                altered["notice_sha256"] = "changed"
            elif change == "expression":
                altered["declared_expression"] = "GPL-2.0+ OR MIT"
            elif change == "selection":
                altered["selected_license"] = "Apache-2.0"
            elif change == "missing_terms":
                evidence = ""
            else:
                text += b"// SPDX-License-Identifier: MIT\n"
                altered["notice_sha256"] = attribution.digest(text)
            with (
                self.subTest(change=change),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.validate_native_licenses(text, evidence, altered)
        for expression in (
            "GPL-2.0+ AND MIT",
            "GPL-2.0+ and MIT",
            "GPL-2.0+ OR MIT AND ISC",
            "(GPL-2.0+ OR MIT)",
        ):
            text = NATIVE_DUAL_NOTICE.replace(
                NATIVE_DUAL_EXPRESSION.encode(), expression.encode()
            )
            altered = dict(
                review,
                declared_expression=expression,
                notice_sha256=attribution.digest(text),
            )
            with (
                self.subTest(expression=expression),
                self.assertRaises(attribution.AttributionError),
            ):
                attribution.validate_native_licenses(text, MIT, altered)
        with self.assertRaises(attribution.AttributionError):
            attribution.validate_native_licenses(NATIVE_DUAL_NOTICE, MIT)

    def test_native_review_bundle_preserves_original_notice_source_and_mit(self):
        package, policy = self.native_review_fixture()
        (self.root / "LICENSE").write_text(MIT)
        (self.root / "NOTICE").write_text("fixture root notice")
        (self.root / "Cargo.lock").write_text(
            "version = 4\n\n[[package]]\n"
            + "".join(
                f"{key} = {json.dumps(package[key])}\n"
                for key in ("name", "version", "source", "checksum")
            )
        )
        graph = {
            "workspace_root": str(self.root),
            "artifact_root": package,
            "selected": [package],
        }
        output = self.root / "bundle"
        output.mkdir()
        manifest = attribution.write_bundle(
            output, self.root, [("artifact", graph)], "fixture-target", policy
        )
        record = manifest["packages"][0]
        self.assertEqual(
            record["native_selected_licenses"], {NATIVE_DUAL_PATH: ["MIT"]}
        )
        self.assertEqual(
            record["native_reviewed_selections"][NATIVE_DUAL_PATH][
                "declared_expression"
            ],
            NATIVE_DUAL_EXPRESSION,
        )
        notice = (
            output
            / "packages"
            / record["id"]
            / "native-notices"
            / (NATIVE_DUAL_PATH + ".txt")
        )
        self.assertEqual(notice.read_bytes(), NATIVE_DUAL_NOTICE)
        self.assertEqual(
            (output / "packages" / record["id"] / "LICENSE").read_text(), MIT
        )
        self.assertEqual(
            (output / "THIRD_PARTY_LICENSES/hello.c").read_bytes(),
            (self.root / "THIRD_PARTY_LICENSES/hello.c").read_bytes(),
        )
        root = Path(package["manifest_path"]).parent
        (root / "test/unreviewed.c").write_bytes((root / NATIVE_DUAL_PATH).read_bytes())
        rejected = self.root / "rejected"
        rejected.mkdir()
        with self.assertRaisesRegex(attribution.AttributionError, "Unreviewed SPDX"):
            attribution.write_bundle(
                rejected, self.root, [("artifact", graph)], "fixture-target", policy
            )

    def test_complete_bundle_deterministic_guest_mpl_and_manifest_hashes(self):
        (self.root / "LICENSE").write_text(MIT)
        (self.root / "NOTICE.md").write_text("Root attribution")
        (self.root / "THIRD_PARTY_LICENSES").mkdir()
        (self.root / "THIRD_PARTY_LICENSES" / "Inherited.txt").write_text(MIT)
        (self.root / "Cargo.lock").write_text("version = 4\n")
        app = self.package("app")
        guest = self.package("guest", "MPL-2.0")
        for package, license_text in ((app, MIT), (guest, MPL)):
            Path(package["manifest_path"]).with_name("LICENSE").write_text(license_text)
        graphs = [
            (
                label,
                {
                    "workspace_root": str(self.root),
                    "artifact_root": package,
                    "selected": [package],
                },
            )
            for label, package in (("artifact", app), ("guest", guest))
        ]
        bundles = [self.root / name for name in ("one", "two")]
        for output in bundles:
            output.mkdir()
            attribution.write_bundle(output, self.root, graphs, "fixture-target", {})
        self.assertEqual(
            {
                p.relative_to(bundles[0]): p.read_bytes()
                for p in bundles[0].rglob("*")
                if p.is_file()
            },
            {
                p.relative_to(bundles[1]): p.read_bytes()
                for p in bundles[1].rglob("*")
                if p.is_file()
            },
        )
        manifest = json.loads((bundles[0] / "manifest.json").read_text())
        self.assertNotIn(str(self.root), json.dumps(manifest))
        self.assertEqual(
            [g["default_features"] for g in manifest["graphs"]], [True, True]
        )
        self.assertEqual(len(list((bundles[0] / "sources").iterdir())), 1)
        for entry in manifest["files"]:
            self.assertEqual(
                entry["sha256"],
                attribution.digest((bundles[0] / entry["path"]).read_bytes()),
            )
        self.assertEqual((bundles[0] / "NOTICE").read_text(), "Root attribution")

    def test_highlight_asset_policy_ships_licenses_and_modified_sources(self):
        repository = Path(__file__).resolve().parent.parent
        version = tomllib.loads((repository / "Cargo.toml").read_text())["workspace"][
            "package"
        ]["version"]
        policy = attribution.load_policy(repository)
        self.assertIn(f"caudra-highlight@{version}", policy["packages"])
        licenses = {
            path: (repository / path).read_bytes()
            for path in (
                "THIRD_PARTY_LICENSES/SublimeRhai.txt",
                "THIRD_PARTY_LICENSES/VscodeTlaplus.txt",
            )
        }
        grammars = {
            path: (repository / "caudra-highlight" / path).read_bytes()
            for path in (
                "syntaxes/rhai.sublime-syntax",
                "syntaxes/tlaplus.sublime-syntax",
                "syntaxes/pluscal.sublime-syntax",
                "syntaxes/tlaplus-cfg.sublime-syntax",
            )
        }
        (self.root / "THIRD_PARTY_LICENSES").mkdir()
        for path, license_bytes in licenses.items():
            (self.root / path).write_bytes(license_bytes)
        (self.root / "LICENSE").write_bytes((repository / "LICENSE").read_bytes())
        (self.root / "NOTICE.md").write_bytes((repository / "NOTICE.md").read_bytes())
        (self.root / "Cargo.lock").write_text("version = 4\n")
        package = self.package("caudra-highlight", "Apache-2.0")
        package.update(version=version, source=None)
        root = Path(package["manifest_path"]).parent
        (root / "syntaxes").mkdir()
        for path, grammar_bytes in grammars.items():
            (root / path).write_bytes(grammar_bytes)
        graphs = [
            (
                "artifact",
                {
                    "workspace_root": str(self.root),
                    "artifact_root": package,
                    "selected": [package],
                },
            )
        ]
        output = self.root / "evidence"
        output.mkdir()
        manifest = attribution.write_bundle(
            output, self.root, graphs, "fixture-target", policy
        )
        record = manifest["packages"][0]
        self.assertEqual(record["selected_license"], ["Apache-2.0", "MIT", "MPL-2.0"])
        for path, license_bytes in licenses.items():
            self.assertEqual((output / path).read_bytes(), license_bytes)
        with tarfile.open(output / record["source_archive"], "r:gz") as archive:
            for path, grammar_bytes in grammars.items():
                grammar = archive.extractfile(path)
                assert grammar is not None
                self.assertEqual(grammar.read(), grammar_bytes)
        compact = self.root / "compact"
        attribution.write_compact_bundle(compact, output)
        notices = (compact / "THIRD_PARTY_NOTICES.txt").read_bytes()
        for license_bytes in licenses.values():
            self.assertIn(license_bytes, notices)
        with tarfile.open(compact / attribution.EVIDENCE_ARCHIVE, "r:gz") as archive:
            evidence = archive.extractfile(record["source_archive"])
            assert evidence is not None
            self.assertEqual(
                evidence.read(), (output / record["source_archive"]).read_bytes()
            )

    def compact_fixture(self):
        (self.root / "LICENSE").write_bytes(MIT.encode())
        (self.root / "NOTICE").write_bytes(NON_ASCII_TEXT.encode() + b"\r\n")
        supplements = self.root / "THIRD_PARTY_LICENSES"
        supplements.mkdir()
        (supplements / "Inherited.txt").write_bytes(MIT.encode())
        (self.root / "Cargo.lock").write_text("version = 4\n")
        app = self.package("app")
        guest = self.package("guest", "MPL-2.0")
        grammar = self.package("grammar")
        for package, text in ((app, MIT), (guest, MPL), (grammar, MIT)):
            root = Path(package["manifest_path"]).parent
            (root / "LICENSE").write_bytes(text.encode())
            (root / "source.rs").write_bytes(SOURCE_BYTES)
        native = Path(app["manifest_path"]).parent / "native"
        native.mkdir()
        (native / "COPYING").write_bytes(MPL.encode())
        (native / "source.c").write_bytes(NATIVE_NOTICE + b"\nint value = 42;\n")
        graphs = [
            (
                label,
                {
                    "workspace_root": str(self.root),
                    "artifact_root": package,
                    "selected": [package],
                },
            )
            for label, package in (
                ("artifact", app),
                ("guest", guest),
                ("syntax-guest", grammar),
            )
        ]
        evidence = self.root / "evidence"
        evidence.mkdir()
        attribution.write_bundle(evidence, self.root, graphs, "fixture-target", {})
        return evidence, graphs

    def test_binary_build_identity_survives_compaction(self):
        with patch.dict(os.environ, CAUDRA_BUILD_REVISION=RUNTIME_COMMIT):
            evidence, _ = self.compact_fixture()
        build = json.loads((evidence / "manifest.json").read_bytes())["caudra_build"]
        self.assertEqual(build["revision"], RUNTIME_COMMIT)
        self.assertGreater(build["computer_protocol"], 0)
        self.assertGreater(build["link_wire"], 0)
        self.assertNotIn("revision", attribution.caudra_build(None))
        compact = attribution.write_compact_bundle(self.root / "compact", evidence)
        self.assertEqual(compact["caudra_build"], build)
        with self.assertRaises(attribution.AttributionError):
            attribution.caudra_build(RUNTIME_COMMIT[:8])

    def test_compact_six_files_hashes_label_and_exact_deterministic_evidence(self):
        evidence, _ = self.compact_fixture()
        original = {
            path.relative_to(evidence).as_posix(): path.read_bytes()
            for path in evidence.rglob("*")
            if path.is_file()
        }
        outputs = [self.root / name for name in ("compact-one", "compact-two")]
        for output, timestamp in zip(outputs, (123456789, 987654321), strict=True):
            for path in evidence.rglob("*"):
                os.utime(path, (timestamp, timestamp))
            attribution.write_compact_bundle(output, evidence)
        self.assertEqual(
            {p.name: p.read_bytes() for p in outputs[0].iterdir()},
            {p.name: p.read_bytes() for p in outputs[1].iterdir()},
        )
        output = outputs[0]
        self.assertEqual({p.name for p in output.iterdir()}, COMPACT_FILES)
        self.assertTrue(
            all(p.is_file() and not p.is_symlink() for p in output.iterdir())
        )
        manifest = json.loads((output / "manifest.json").read_bytes())
        self.assertEqual(
            (manifest["schema_version"], manifest["layout"]), (2, "compact")
        )
        self.assertEqual(manifest["target"], "fixture-target")
        self.assertEqual(manifest["distribution"], "binary-artifact")
        self.assertEqual(
            [
                (g["name"], g["package"], g["version"], g["default_features"])
                for g in manifest["graphs"]
            ],
            [
                ("artifact", "app", "1.0.0", True),
                ("guest", "guest", "1.0.0", True),
                ("syntax-guest", "grammar", "1.0.0", True),
            ],
        )
        self.assertEqual(
            [entry["path"] for entry in manifest["files"]],
            sorted(COMPACT_FILES - {"manifest.json"}),
        )
        for entry in manifest["files"]:
            data = (output / entry["path"]).read_bytes()
            self.assertEqual(
                (entry["sha256"], entry["size"]), (attribution.digest(data), len(data))
            )
        for name in ("LICENSE", "NOTICE"):
            self.assertEqual((output / name).read_bytes(), original[name])
        instructions = (output / "ATTRIBUTION.txt").read_bytes()
        self.assertEqual(instructions.splitlines()[0], b"CAUDRA-ATTRIBUTION compact-v2")
        self.assertIn(b"companion's sources/*.tar.gz", instructions)
        self.assertTrue(instructions.endswith(original["ATTRIBUTION.txt"]))
        reference = manifest["evidence_manifest"]
        self.assertEqual(reference["archive"], "attribution.tar.gz")
        self.assertEqual(reference["member"], "manifest.json")
        self.assertEqual(
            reference["sha256"], attribution.digest(original["manifest.json"])
        )
        self.assertEqual(reference["size"], len(original["manifest.json"]))
        with tarfile.open(output / reference["archive"]) as archive:
            self.assertEqual(archive.getnames(), sorted(original))
            for member in archive:
                self.assertTrue(member.isfile())
                self.assertEqual(
                    (member.mtime, member.uid, member.gid, member.mode),
                    (0, 0, 0, 0o644),
                )
                extracted = archive.extractfile(member)
                assert extracted is not None
                self.assertEqual(extracted.read(), original[member.name])
        inner = json.loads(original["manifest.json"])
        self.assertEqual(inner["schema_version"], 1)
        self.assertEqual(
            len([p for p in inner["packages"] if p.get("source_archive")]), 2
        )
        for package in inner["packages"]:
            if not package.get("source_archive"):
                continue
            with tarfile.open(
                fileobj=io.BytesIO(original[package["source_archive"]])
            ) as archive:
                source = archive.extractfile("source.rs")
                assert source is not None
                self.assertEqual(source.read(), SOURCE_BYTES)
                for entry in package["source_files"]:
                    extracted = archive.extractfile(entry["path"])
                    assert extracted is not None
                    data = extracted.read()
                    self.assertEqual(entry["sha256"], attribution.digest(data))
        notices = (output / "THIRD_PARTY_NOTICES.txt").read_bytes()
        for text in (
            MIT.encode(),
            MPL.encode(),
            NATIVE_NOTICE,
            RUNTIME_REPORT,
            original["NOTICE"],
        ):
            self.assertEqual(notices.count(text), 1)
        for package in inner["packages"]:
            for path in package["notices"]:
                self.assertIn(("Companion member: " + path).encode(), notices)
                self.assertIn(original[path], notices)
            self.assertIn(("id: " + package["id"]).encode(), notices)
        self.assertIn(b"Native source path: native/source.c", notices)
        self.assertIn(b"graphs: artifact", notices)
        self.assertIn(b"graphs: guest", notices)
        self.assertIn(b"graphs: syntax-guest", notices)
        self.assertNotIn(b"int value = 42;", notices)

    def test_compact_rejects_bad_inventory_paths_hashes_and_unlisted_files(self):
        evidence, _ = self.compact_fixture()
        path = evidence / "manifest.json"
        original = path.read_bytes()
        for bad_path in (
            "../outside",
            "/absolute",
            "C:/escape",
            "foo\\bar",
            "./LICENSE",
            "manifest.json",
        ):
            with self.subTest(path=bad_path):
                manifest = json.loads(original)
                manifest["files"][0]["path"] = bad_path
                path.write_text(json.dumps(manifest), encoding="utf-8")
                with self.assertRaises(attribution.AttributionError):
                    attribution.write_compact_bundle(self.root / "compact", evidence)
                self.assertFalse((self.root / "compact").exists())
        for field, value in (("sha256", "0" * 64), ("size", -1)):
            manifest = json.loads(original)
            manifest["files"][0][field] = value
            path.write_text(json.dumps(manifest), encoding="utf-8")
            with self.assertRaisesRegex(attribution.AttributionError, "hash/size"):
                attribution.write_compact_bundle(self.root / "compact", evidence)
        path.write_bytes(original)
        (evidence / "unlisted").write_bytes(b"extra")
        with self.assertRaisesRegex(attribution.AttributionError, "inventory"):
            attribution.write_compact_bundle(self.root / "compact", evidence)

    def test_compact_rejects_duplicate_and_malformed_inventory_entries(self):
        evidence, _ = self.compact_fixture()
        path = evidence / "manifest.json"
        original = json.loads(path.read_bytes())
        malformed = [None, {}, "LICENSE", [None], ["LICENSE"], [{}]]
        malformed.extend([{"path": value}] for value in (None, 1, True, [], {}))
        duplicate = copy.deepcopy(original["files"])
        duplicate.append(copy.deepcopy(duplicate[0]))
        malformed.append(duplicate)
        for entries in malformed:
            with self.subTest(entries=entries):
                manifest = {**original, "files": entries}
                path.write_text(json.dumps(manifest), encoding="utf-8")
                with self.assertRaisesRegex(attribution.AttributionError, "inventory"):
                    attribution.write_compact_bundle(self.root / "compact", evidence)
                self.assertFalse((self.root / "compact").exists())

    def test_compact_rejects_symlinks_and_existing_or_nested_output(self):
        evidence, _ = self.compact_fixture()
        output = self.root / "compact"
        output.mkdir()
        marker = output / "preserve"
        marker.write_bytes(MIT.encode())
        with self.assertRaisesRegex(attribution.AttributionError, "already exist"):
            attribution.write_compact_bundle(output, evidence)
        self.assertEqual(marker.read_bytes(), MIT.encode())
        with self.assertRaisesRegex(attribution.AttributionError, "outside"):
            attribution.write_compact_bundle(evidence / "nested", evidence)
        link = self.root / "link"
        link.symlink_to(output, target_is_directory=True)
        with self.assertRaisesRegex(attribution.AttributionError, "already exist"):
            attribution.write_compact_bundle(link, evidence)
        broken = self.root / "broken"
        broken.symlink_to(self.root / "missing")
        with self.assertRaisesRegex(attribution.AttributionError, "already exist"):
            attribution.write_compact_bundle(broken, evidence)
        for target in (output, self.root / "LICENSE"):
            with self.subTest(target=target):
                escape = evidence / "escape"
                escape.symlink_to(target, target_is_directory=target.is_dir())
                with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
                    attribution.write_compact_bundle(self.root / "fresh", evidence)
                escape.unlink()

    def test_compact_rejects_non_utf8_legal_text_without_replacement(self):
        evidence, _ = self.compact_fixture()
        manifest = json.loads((evidence / "manifest.json").read_bytes())
        entry = next(entry for entry in manifest["files"] if entry["path"] == "NOTICE")
        entry.update(attribution.emit_file(evidence, "NOTICE", INVALID_UTF8))
        (evidence / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
        with self.assertRaises(UnicodeDecodeError):
            attribution.write_compact_bundle(self.root / "compact", evidence)
        self.assertFalse((self.root / "compact").exists())

    def test_cli_defaults_to_compact_and_expanded_preserves_schema_one(self):
        evidence, graphs = self.compact_fixture()
        versions = "caudra-link/src/lib.rs"
        (self.root / versions).parent.mkdir(parents=True)
        shutil.copy(attribution.ROOT / versions, self.root / versions)
        for layout in (None, "compact", "expanded"):
            with self.subTest(layout=layout):
                output = self.root / (layout or "default")
                arguments = [
                    "build-attribution.py",
                    "--manifest-path",
                    str(self.root / "Cargo.toml"),
                    "--package",
                    "caudra",
                    "--target",
                    "fixture-target",
                    "--output-dir",
                    str(output),
                ]
                if layout:
                    arguments += ["--layout", layout]
                with (
                    patch.object(attribution, "ROOT", self.root),
                    patch.object(attribution.sys, "argv", arguments),
                    patch.object(attribution, "load_policy", return_value={}),
                    patch.object(
                        attribution, "load_graph", side_effect=[g for _, g in graphs]
                    ),
                    patch.object(attribution.sys, "stdout"),
                ):
                    self.assertEqual(attribution.main(), 0)
                if layout == "expanded":
                    self.assertEqual(
                        {
                            p.relative_to(evidence): p.read_bytes()
                            for p in evidence.rglob("*")
                            if p.is_file()
                        },
                        {
                            p.relative_to(output): p.read_bytes()
                            for p in output.rglob("*")
                            if p.is_file()
                        },
                    )
                else:
                    self.assertEqual({p.name for p in output.iterdir()}, COMPACT_FILES)

    def test_failed_compact_cli_cleans_staging_without_publishing(self):
        _, graphs = self.compact_fixture()
        before = set(self.root.iterdir())
        output = self.root / "output"

        def fail_compaction(staged, evidence):
            self.assertTrue((evidence / "manifest.json").is_file())
            staged.mkdir()
            (staged / "partial").write_bytes(MIT.encode())
            raise OSError("fixture write failure")

        with (
            patch.object(attribution, "ROOT", self.root),
            patch.object(
                attribution.sys,
                "argv",
                [
                    "build-attribution.py",
                    "--manifest-path",
                    str(self.root / "Cargo.toml"),
                    "--package",
                    "caudra",
                    "--target",
                    "fixture-target",
                    "--output-dir",
                    str(output),
                ],
            ),
            patch.object(attribution, "load_policy", return_value={}),
            patch.object(attribution, "load_graph", side_effect=[g for _, g in graphs]),
            patch.object(
                attribution, "write_compact_bundle", side_effect=fail_compaction
            ),
            patch.object(attribution.sys, "stderr"),
        ):
            self.assertEqual(attribution.main(), 1)
        self.assertEqual(set(self.root.iterdir()), before)

    @unittest.skipUnless(
        shutil.which("git"), "Git needed for checkout integration fixture"
    )
    def test_autocrlf_checkout_preserves_pinned_license_bytes(self):
        repository = Path(__file__).resolve().parent.parent
        checkout = self.root / "checkout"
        checkout.mkdir()
        shutil.copyfile(repository / ".gitattributes", checkout / ".gitattributes")
        shutil.copytree(
            repository / "THIRD_PARTY_LICENSES", checkout / "THIRD_PARTY_LICENSES"
        )
        canonical_crlf = checkout / "THIRD_PARTY_LICENSES" / "canonical-crlf.txt"
        canonical_crlf.write_bytes(MIT.replace("\n", "\r\n").encode())
        control = checkout / "control.txt"
        control.write_bytes(MIT.encode())
        git = [
            "git",
            "-c",
            "core.autocrlf=true",
            "-c",
            "core.safecrlf=false",
            "-c",
            f"core.attributesFile={os.devnull}",
        ]
        env = {
            **os.environ,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
        }
        for args in (["init", "--quiet"], ["add", "."]):
            subprocess.run(
                git + args, cwd=checkout, env=env, check=True, capture_output=True
            )
        shutil.rmtree(checkout / "THIRD_PARTY_LICENSES")
        control.unlink()
        subprocess.run(
            git + ["checkout-index", "--all", "--force"],
            cwd=checkout,
            env=env,
            check=True,
            capture_output=True,
        )
        self.assertEqual(control.read_bytes(), MIT.replace("\n", "\r\n").encode())
        self.assertEqual(
            canonical_crlf.read_bytes(), MIT.replace("\n", "\r\n").encode()
        )
        policy = attribution.load_policy(checkout)
        entries = [
            entry
            for package in policy["packages"].values()
            for entry in package.get("files", [])
        ]
        entries += [
            notice
            for source in policy["git_sources"].values()
            for notice in source["notices"]
            if "path" in notice
        ]
        self.assertTrue(entries)
        for entry in entries:
            with self.subTest(path=entry["path"]):
                data = attribution.regular_file(
                    attribution.confined_file(checkout, entry["path"])
                )
                self.assertEqual(attribution.digest(data), entry["sha256"])

    def test_locked_clipboard_supplement_supplies_missing_bsl_text(self):
        repository = Path(__file__).resolve().parent.parent
        locked = tomllib.loads((repository / "Cargo.lock").read_text())
        dependency = next(p for p in locked["package"] if p["name"] == "clipboard-win")
        policy = attribution.load_policy(repository)
        key = dependency["name"] + "@" + dependency["version"]
        supplement = policy["packages"][key]
        package = self.package("clipboard-win", "BSL-1.0")
        package.update(
            version=dependency["version"],
            source=dependency["source"],
            checksum=dependency["checksum"],
        )
        vcs_path = Path(package["manifest_path"]).parent / ".cargo_vcs_info.json"
        vcs_path.write_text(json.dumps(supplement["provenance"]["cargo_vcs_info"]))
        with self.assertRaisesRegex(
            attribution.AttributionError, "Missing license texts"
        ):
            attribution.package_licenses(package, repository, {})
        found, expression, chosen = attribution.package_licenses(
            package, repository, policy
        )
        self.assertEqual(expression, "BSL-1.0")
        self.assertEqual(chosen, ["BSL-1.0"])
        self.assertEqual([name for _, name in found], supplement["required_files"])
        for field, value, error in (
            ("version", "unreviewed", "Missing license texts"),
            ("checksum", "changed", "package checksum mismatch"),
            ("license", "MIT", "declared-license mismatch"),
        ):
            with self.subTest(field=field):
                changed = {**package, field: value}
                with self.assertRaisesRegex(attribution.AttributionError, error):
                    attribution.package_licenses(changed, repository, policy)
        vcs_path.write_text(json.dumps({"git": {"sha1": "changed"}, "path_in_vcs": ""}))
        with self.assertRaisesRegex(attribution.AttributionError, "revision mismatch"):
            attribution.package_licenses(package, repository, policy)

    def test_locked_objc2_io_kit_supplement_preserves_declaration_and_apache_text(self):
        repository = Path(__file__).resolve().parent.parent
        locked = tomllib.loads((repository / "Cargo.lock").read_text())
        dependency = next(p for p in locked["package"] if p["name"] == "objc2-io-kit")
        policy = attribution.load_policy(repository)
        key = dependency["name"] + "@" + dependency["version"]
        supplement = policy["packages"][key]
        expression = "Zlib OR Apache-2.0 OR MIT"
        package = self.package("objc2-io-kit", expression)
        package.update(
            version=dependency["version"],
            source=dependency["source"],
            checksum=dependency["checksum"],
        )
        vcs_path = Path(package["manifest_path"]).parent / ".cargo_vcs_info.json"
        vcs_path.write_text(json.dumps(supplement["provenance"]["cargo_vcs_info"]))
        with self.assertRaisesRegex(
            attribution.AttributionError, "Missing license texts"
        ):
            attribution.package_licenses(package, repository, {})
        found, actual_expression, chosen = attribution.package_licenses(
            package, repository, policy
        )
        self.assertEqual(actual_expression, expression)
        self.assertEqual(chosen, ["Apache-2.0"])
        self.assertEqual(
            [name for _, name in found], sorted(supplement["required_files"])
        )
        declaration = next(path for path, name in found if name.endswith("LICENSE.md"))
        self.assertIn("## Apple SDKs", declaration.read_text())
        with self.assertRaisesRegex(
            attribution.AttributionError, "Missing license text evidence"
        ):
            attribution.choose_license(expression, declaration.read_text())
        for field, value, error in (
            ("version", "unreviewed", "Missing license texts"),
            ("checksum", "changed", "package checksum mismatch"),
            ("license", "MIT", "declared-license mismatch"),
            ("source", "registry+https://unreviewed.invalid", "Missing license texts"),
        ):
            with (
                self.subTest(field=field),
                self.assertRaisesRegex(attribution.AttributionError, error),
            ):
                attribution.package_licenses(
                    {**package, field: value}, repository, policy
                )
        for field, value in (
            ("git", {"sha1": "changed"}),
            ("path_in_vcs", "framework-crates/another-crate"),
        ):
            with self.subTest(vcs_field=field):
                vcs = {**supplement["provenance"]["cargo_vcs_info"], field: value}
                vcs_path.write_text(json.dumps(vcs))
                with self.assertRaisesRegex(
                    attribution.AttributionError, "revision mismatch"
                ):
                    attribution.package_licenses(package, repository, policy)

    def test_locked_yamux_supplement_supplies_both_offered_texts(self):
        repository = Path(__file__).resolve().parent.parent
        locked = tomllib.loads((repository / "Cargo.lock").read_text())
        dependency = next(p for p in locked["package"] if p["name"] == "yamux")
        policy = attribution.load_policy(repository)
        key = dependency["name"] + "@" + dependency["version"]
        supplement = policy["packages"][key]
        expression = "Apache-2.0 OR MIT"
        package = self.package("yamux", expression)
        package.update(
            version=dependency["version"],
            source=dependency["source"],
            checksum=dependency["checksum"],
        )
        vcs_path = Path(package["manifest_path"]).parent / ".cargo_vcs_info.json"
        vcs_path.write_text(json.dumps(supplement["provenance"]["cargo_vcs_info"]))
        with self.assertRaisesRegex(
            attribution.AttributionError, "Missing license texts"
        ):
            attribution.package_licenses(package, repository, {})
        found, actual_expression, chosen = attribution.package_licenses(
            package, repository, policy
        )
        self.assertEqual(actual_expression, expression)
        self.assertEqual(chosen, ["Apache-2.0"])
        self.assertEqual([name for _, name in found], supplement["required_files"])
        for (path, _), offered in zip(found, ("Apache-2.0", "MIT"), strict=True):
            with self.subTest(offered=offered):
                self.assertEqual(
                    attribution.choose_license(expression, path.read_text()), [offered]
                )
        for field, value, error in (
            ("version", "unreviewed", "Missing license texts"),
            ("checksum", "changed", "package checksum mismatch"),
            ("license", "MIT", "declared-license mismatch"),
        ):
            with (
                self.subTest(field=field),
                self.assertRaisesRegex(attribution.AttributionError, error),
            ):
                attribution.package_licenses(
                    {**package, field: value}, repository, policy
                )
        for field, value in (
            ("git", {"sha1": "changed"}),
            ("path_in_vcs", "test-harness"),
        ):
            with self.subTest(vcs_field=field):
                vcs = {**supplement["provenance"]["cargo_vcs_info"], field: value}
                vcs_path.write_text(json.dumps(vcs))
                with self.assertRaisesRegex(
                    attribution.AttributionError, "revision mismatch"
                ):
                    attribution.package_licenses(package, repository, policy)

    def test_supplement_rejects_changed_line_endings(self):
        package = self.package()
        license_path = self.root / "supplement.txt"
        license_path.write_bytes(MIT.encode())
        policy = {
            "packages": {
                "dependency@1.0.0": {
                    "files": [
                        {
                            "path": "supplement.txt",
                            "sha256": attribution.digest(MIT.encode()),
                        }
                    ]
                }
            }
        }
        self.assertEqual(
            attribution.package_licenses(package, self.root, policy)[2], ["MIT"]
        )
        license_path.write_bytes(MIT.replace("\n", "\r\n").encode())
        with self.assertRaisesRegex(attribution.AttributionError, "hash mismatch"):
            attribution.package_licenses(package, self.root, policy)

    def test_supplement_requires_matching_hash(self):
        package = self.package()
        license_path = self.root / "supplement.txt"
        license_path.write_text(MIT)
        policy = {
            "packages": {
                "dependency@1.0.0": {
                    "files": [{"path": "supplement.txt", "sha256": "wrong"}]
                }
            }
        }
        with self.assertRaisesRegex(attribution.AttributionError, "hash mismatch"):
            attribution.package_licenses(package, self.root, policy)

    def test_supplement_parent_symlink_refused(self):
        package = self.package()
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "LICENSE").write_text(MIT)
        (self.root / "link").symlink_to(outside, target_is_directory=True)
        policy = {
            "packages": {
                "dependency@1.0.0": {
                    "files": [
                        {
                            "path": "link/LICENSE",
                            "sha256": attribution.digest(MIT.encode()),
                        }
                    ]
                }
            }
        }
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.package_licenses(package, self.root, policy)

    def test_external_workspace_inherits_actual_license_not_repository_license(
        self,
    ):
        package = self.package("guest")
        package["source"] = None
        package["workspace_root"] = str(self.root)
        (self.root / "LICENSE").write_text(MIT)
        repository = self.root / "repository"
        repository.mkdir()
        (repository / "LICENSE").write_text("Different license")
        notices, expression, chosen = attribution.package_licenses(
            package, repository, {}
        )
        self.assertEqual(chosen, ["MIT"])
        self.assertEqual(expression, "MIT")
        self.assertIn((self.root / "LICENSE", "workspace/LICENSE"), notices)

    def test_vendored_git_uses_only_pinned_package_and_license_evidence(self):
        package = self.package()
        package["source"] = "git+https://example.invalid/source#" + "a" * 40
        manifest = Path(package["manifest_path"])
        manifest.write_text(
            '[package]\nname = "dependency"\nversion = { workspace = true }\n'
        )
        original = manifest.read_bytes()
        policy = {
            "git_sources": {
                package["source"]: {
                    "packages": {
                        "dependency@1.0.0": [
                            attribution.digest(manifest.read_bytes()),
                            attribution.digest(b"normalized vendored manifest"),
                        ]
                    },
                    "notices": [
                        {
                            "name": "upstream/LICENSE",
                            "text": MIT,
                            "sha256": attribution.digest(MIT.encode()),
                        }
                    ],
                }
            }
        }
        notices, _, selected = attribution.package_licenses(package, self.root, policy)
        self.assertEqual(selected, ["MIT"])
        self.assertIn((MIT.encode(), "upstream/LICENSE"), notices)
        manifest.write_bytes(b"normalized vendored manifest")
        self.assertEqual(
            attribution.package_licenses(package, self.root, policy)[2], ["MIT"]
        )
        manifest.write_text("unverified manifest")
        with self.assertRaisesRegex(attribution.AttributionError, "manifest"):
            attribution.package_licenses(package, self.root, policy)
        resolved = original.replace(b"{ workspace = true }", b'"1.0.0"')
        manifest.write_bytes(resolved)
        with self.assertRaisesRegex(attribution.AttributionError, "manifest"):
            attribution.package_licenses(package, self.root, policy)
        preserved = manifest.with_name("Cargo.toml.orig")
        preserved.write_bytes(original)
        self.assertEqual(
            attribution.package_licenses(package, self.root, policy)[2], ["MIT"]
        )
        self.assertEqual(manifest.read_bytes(), resolved)
        preserved.write_bytes(original + b"\ntampered")
        with self.assertRaisesRegex(attribution.AttributionError, "manifest"):
            attribution.package_licenses(package, self.root, policy)
        preserved.unlink()
        original_path = self.root / "original-manifest"
        original_path.write_bytes(original)
        preserved.symlink_to(original_path)
        with self.assertRaisesRegex(attribution.AttributionError, "symlink"):
            attribution.package_licenses(package, self.root, policy)

    def test_policy_reviews_every_locked_git_package_on_every_platform(self):
        repository = Path(__file__).resolve().parent.parent
        reviewed = attribution.load_policy(repository)["git_sources"]
        lock = tomllib.loads((repository / "Cargo.lock").read_text())
        unreviewed = [
            f"{package['name']}@{package['version']}"
            for package in lock["package"]
            if package.get("source", "").startswith("git+")
            and f"{package['name']}@{package['version']}"
            not in reviewed.get(package["source"], {}).get("packages", {})
        ]
        self.assertEqual(unreviewed, [])

    def test_unreviewed_vendored_git_never_guesses_parent_license(self):
        package = self.package()
        package["source"] = "git+https://example.invalid/source#" + "b" * 40
        (self.root / "LICENSE").write_text(MIT)
        with self.assertRaisesRegex(attribution.AttributionError, "git source"):
            attribution.package_licenses(package, self.root, {})

    def test_failed_cli_removes_partial_bundle_and_preserves_existing_output(self):
        output = self.root / "output"
        arguments = [
            "build-attribution.py",
            "--manifest-path",
            str(self.root / "Cargo.toml"),
            "--package",
            "caudra",
            "--target",
            "fixture-target",
            "--output-dir",
            str(output),
        ]
        with (
            patch.object(attribution.sys, "argv", arguments),
            patch.object(attribution, "load_policy", return_value={}),
            patch.object(attribution, "load_graph", return_value={}),
            patch.object(
                attribution,
                "write_bundle",
                side_effect=attribution.AttributionError("missing license"),
            ),
            patch.object(attribution.sys, "stderr"),
        ):
            self.assertEqual(attribution.main(), 1)
        self.assertFalse(output.exists())
        self.assertEqual(list(self.root.iterdir()), [])
        output.mkdir()
        marker = output / "existing"
        marker.write_text("preserve")
        with (
            patch.object(attribution.sys, "argv", arguments),
            patch.object(attribution.sys, "stderr"),
        ):
            self.assertEqual(attribution.main(), 1)
        self.assertEqual(marker.read_text(), "preserve")

    @unittest.skipUnless(
        shutil.which("cargo"), "Cargo needed for graph integration fixture"
    )
    def test_guest_cargo_discovers_its_own_config_outside_current_directory(self):
        for name in ("guest", "config-only-dependency"):
            directory = self.root / name
            (directory / "src").mkdir(parents=True)
            (directory / "src/lib.rs").write_text("")
            (directory / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "1.0.0"\n'
            )
        guest = self.root / "guest"
        with (guest / "Cargo.toml").open("a") as manifest:
            manifest.write('[dependencies]\nconfig-only-dependency = "=1.0.0"\n')
        (guest / ".cargo").mkdir()
        (guest / ".cargo/config.toml").write_text(
            "[patch.crates-io]\nconfig-only-dependency = { path = "
            + json.dumps(str(self.root / "config-only-dependency"))
            + " }\n"
        )
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline"],
            cwd=guest,
            check=True,
            capture_output=True,
        )
        graph = attribution.load_graph(
            guest / "Cargo.toml", "guest", "x86_64-unknown-linux-gnu"
        )
        self.assertEqual(
            {p["name"] for p in graph["selected"]}, {"guest", "config-only-dependency"}
        )

    @unittest.skipUnless(
        shutil.which("cargo"), "Cargo needed for graph integration fixture"
    )
    def test_real_cargo_target_and_feature_selection(self):
        names = (
            "app",
            "normal",
            "builder",
            "development",
            "windows",
            "optional",
            "other",
            "macro-host",
            "host-helper",
            "shared",
            "leaf",
        )
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nresolver = "2"\nmembers = ' + json.dumps(names) + "\n"
        )
        for name in names:
            crate = self.root / name
            (crate / "src").mkdir(parents=True)
            (crate / "src/lib.rs").write_text("")
            (crate / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "1.0.0"\n'
            )
        with (self.root / "app/Cargo.toml").open("a") as file:
            file.write("""[dependencies]
normal = { path = "../normal" }
shared = { path = "../shared" }
macro-host = { path = "../macro-host" }
[build-dependencies]
builder = { path = "../builder" }
[dev-dependencies]
development = { path = "../development" }
normal = { path = "../normal", features = ["extra"] }
[target.'cfg(windows)'.dependencies]
windows = { path = "../windows" }
""")
        with (self.root / "normal/Cargo.toml").open("a") as file:
            file.write("""[dependencies]
shared = { path = "../shared" }
optional = { path = "../optional", optional = true }
[features]
extra = ["dep:optional"]
""")
        with (self.root / "other/Cargo.toml").open("a") as file:
            file.write(
                '[dependencies]\nnormal = { path = "../normal", features = ["extra"] }\n'
            )
        with (self.root / "macro-host/Cargo.toml").open("a") as file:
            file.write(
                '[lib]\nproc-macro = true\n[dependencies]\nhost-helper = { path = "../host-helper" }\n'
            )
        with (self.root / "shared/Cargo.toml").open("a") as file:
            file.write('[dependencies]\nleaf = { path = "../leaf" }\n')
        manifest = self.root / "Cargo.toml"
        subprocess.run(
            [
                "cargo",
                "generate-lockfile",
                "--offline",
                "--manifest-path",
                str(manifest),
            ],
            check=True,
            capture_output=True,
        )
        outputs = []
        check_output = subprocess.check_output

        def query(*args, **kwargs):
            output = check_output(*args, **kwargs)
            outputs.append(output)
            return output

        for target, expected in (
            ("x86_64-unknown-linux-gnu", {"app", "normal", "builder"}),
            ("aarch64-apple-darwin", {"app", "normal", "builder"}),
            ("x86_64-pc-windows-msvc", {"app", "normal", "builder", "windows"}),
        ):
            with (
                self.subTest(target=target),
                patch.dict(os.environ, {"CARGO_TERM_COLOR": "always"}),
            ):
                outputs.clear()
                with patch.object(
                    attribution.subprocess, "check_output", side_effect=query
                ):
                    graph = attribution.load_graph(manifest, "app", target)
                self.assertEqual(len(outputs), 3)
                for tree in outputs[1:]:
                    self.assertIn(" (*)", tree)
                    self.assertNotIn("\x1b", tree)
                expected |= {"shared", "leaf"}
                self.assertEqual(
                    {p["name"] for p in graph["selected"]},
                    expected | {"macro-host", "host-helper"},
                )
                self.assertEqual(
                    {
                        p["name"]
                        for p in graph["selected"]
                        if p["id"] in graph["runtime_ids"]
                    },
                    expected,
                )


class RustRuntimeTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.manifest = self.root / "project/Cargo.toml"
        self.manifest.parent.mkdir()
        self.manifest.write_text("")
        (self.root / "rust-toolchain.toml").write_text(
            f'[toolchain]\nchannel = "{RUNTIME_VERSION}"\n'
        )
        self.sysroot = self.root / "sysroot"
        self.docs = self.sysroot / "share/doc/rust"
        (self.docs / "licenses").mkdir(parents=True)
        (self.docs / "COPYRIGHT-library.html").write_bytes(RUNTIME_REPORT)
        (self.docs / "COPYRIGHT.html").write_text("COMPILER ONLY - DO NOT COPY")
        (self.docs / "licenses/MIT.txt").write_text(MIT)
        (self.docs / "licenses/Apache-2.0.txt").write_text("Apache license fixture")
        (self.docs / "licenses/BSD-2-Clause.txt").write_text("BSD license fixture")
        (self.docs / "licenses/LLVM-exception.txt").write_text("LLVM exception fixture")
        (self.docs / "licenses/Unicode-3.0.txt").write_text("Unicode license fixture")
        self.policy = {
            "rust_runtime": json.loads(attribution.POLICY.read_bytes())["rust_runtime"]
        }
        self.version = f"rustc {RUNTIME_VERSION}\nrelease: {RUNTIME_VERSION}\ncommit-hash: {RUNTIME_COMMIT}\nhost: fixture-host\n"

    def test_pinned_toolchain_is_preserved_across_manifest_directories(self):
        def compiler(command, *, text, cwd, env, encoding, errors):
            self.assertTrue(text)
            self.assertEqual(env["RUSTUP_TOOLCHAIN"], RUNTIME_VERSION)
            self.assertIn(cwd, [self.manifest.parent, self.root / "guest"])
            return self.version if command == ["rustc", "-vV"] else str(self.sysroot)

        with (
            patch.dict(os.environ, {}, clear=True),
            patch.object(attribution.subprocess, "check_output", side_effect=compiler),
        ):
            for manifest in (self.manifest, self.root / "guest/Cargo.toml"):
                runtime = attribution.discover_rust_runtime(
                    manifest, self.root, self.policy
                )
                self.assertEqual(runtime["release"], RUNTIME_VERSION)
            self.assertNotIn("RUSTUP_TOOLCHAIN", os.environ)

    def test_explicit_conflicting_toolchain_is_not_silently_replaced(self):
        override = "1.98.0"

        def compiler(command, *, text, cwd, env, encoding, errors):
            self.assertEqual(env["RUSTUP_TOOLCHAIN"], override)
            return self.version.replace(RUNTIME_VERSION, override)

        with (
            patch.dict(os.environ, {"RUSTUP_TOOLCHAIN": override}),
            patch.object(attribution.subprocess, "check_output", side_effect=compiler),
            self.assertRaisesRegex(attribution.AttributionError, "toolchain mismatch"),
        ):
            attribution.discover_rust_runtime(self.manifest, self.root, self.policy)

    def discover(self, version=None):
        with patch.object(
            attribution.subprocess,
            "check_output",
            side_effect=[
                self.version if version is None else version,
                str(self.sysroot) + "\n",
            ],
        ) as run:
            result = attribution.discover_rust_runtime(
                self.manifest, self.root, self.policy
            )
        self.assertEqual(
            [call.kwargs["cwd"] for call in run.call_args_list],
            [self.manifest.parent] * 2,
        )
        self.assertEqual(run.call_args_list[0].args[0], ["rustc", "-vV"])
        self.assertEqual(run.call_args_list[1].args[0], ["rustc", "--print", "sysroot"])
        return result

    def test_rustc_streams_decode_strict_utf8_under_windows_locale(self):
        sysroot = self.sysroot.with_name(NON_ASCII_TEXT)
        self.sysroot.rename(sysroot)
        streams = [
            (self.version + f"fixture: {NON_ASCII_TEXT}\n").encode("utf-8"),
            (str(sysroot) + "\n").encode("utf-8"),
        ]
        for invalid_stream in (None, 0, 1):
            outputs = iter(
                INVALID_UTF8 if index == invalid_stream else data
                for index, data in enumerate(streams)
            )
            with (
                self.subTest(invalid_stream=invalid_stream),
                patch.object(subprocess, "_text_encoding", return_value="cp1252"),
                patch.object(
                    attribution.subprocess,
                    "check_output",
                    side_effect=lambda command, outputs=outputs, **kwargs: (
                        captured_output(next(outputs), **kwargs)
                    ),
                ),
            ):
                if invalid_stream is not None:
                    with self.assertRaises(UnicodeDecodeError):
                        attribution.discover_rust_runtime(
                            self.manifest, self.root, self.policy
                        )
                else:
                    result = attribution.discover_rust_runtime(
                        self.manifest, self.root, self.policy
                    )
                    self.assertEqual(result["release"], RUNTIME_VERSION)
                    self.assertEqual(
                        result["files"]["COPYRIGHT-library.html"], RUNTIME_REPORT
                    )

    def test_runtime_missing_empty_or_wrong_report_refuses(self):
        report = self.docs / "COPYRIGHT-library.html"
        report.unlink()
        with self.assertRaisesRegex(attribution.AttributionError, "Rust runtime"):
            self.discover()
        for data in (b"", b" \n", b"compiler-only copyright"):
            report.write_bytes(data)
            with (
                self.subTest(data=data),
                self.assertRaisesRegex(attribution.AttributionError, "Rust runtime"),
            ):
                self.discover()

    def test_runtime_version_commit_and_repository_pin_must_match(self):
        for version in (
            "",
            self.version.replace(RUNTIME_VERSION, "1.98.0"),
            self.version.replace(RUNTIME_COMMIT, "a" * 40),
        ):
            with (
                self.subTest(version=version),
                self.assertRaisesRegex(attribution.AttributionError, "Rust runtime"),
            ):
                self.discover(version)
        (self.root / "rust-toolchain.toml").write_text(
            '[toolchain]\nchannel = "1.98.0"\n'
        )
        with self.assertRaisesRegex(attribution.AttributionError, "Rust runtime"):
            self.discover()

    def test_runtime_links_cannot_escape_and_required_license_text_cannot_be_missing(
        self,
    ):
        for link in ("../secret", "licenses/missing.txt"):
            (self.docs / "COPYRIGHT-library.html").write_bytes(
                RUNTIME_REPORT.replace(b"licenses/MIT.txt", link.encode())
            )
            with (
                self.subTest(link=link),
                self.assertRaises(attribution.AttributionError),
            ):
                self.discover()
        (self.docs / "COPYRIGHT-library.html").write_bytes(RUNTIME_REPORT)
        (self.docs / "licenses/MIT.txt").write_bytes(b"")
        with self.assertRaisesRegex(attribution.AttributionError, "Rust runtime"):
            self.discover()

    def test_runtime_requires_reviewed_unlinked_exception_licenses(self):
        self.assertEqual(
            self.policy["rust_runtime"]["required_license_files"],
            list(RUNTIME_REQUIRED_LICENSES),
        )
        report = RUNTIME_REPORT.replace(
            b"</html>", RUNTIME_UNLINKED_EXCEPTIONS + b"</html>"
        )
        (self.docs / "COPYRIGHT-library.html").write_bytes(report)
        links = attribution.RuntimeLinks()
        links.feed(report.decode())
        links.close()
        self.assertEqual(links.licenses, {"licenses/MIT.txt"})
        original = self.discover()["files"]
        self.assertEqual(original["COPYRIGHT-library.html"], report)
        for relative in RUNTIME_REQUIRED_LICENSES:
            with self.subTest(relative=relative):
                path = self.docs / relative
                self.assertEqual(original[relative], path.read_bytes())
                path.unlink()
                with self.assertRaisesRegex(
                    attribution.AttributionError, "license text missing"
                ) as error:
                    self.discover()
                self.assertIn(relative, str(error.exception))
                path.write_bytes(original[relative])

    def test_runtime_policy_rejects_missing_or_malformed_required_license_inventory(
        self,
    ):
        original = copy.deepcopy(self.policy["rust_runtime"])
        del self.policy["rust_runtime"]["required_license_files"]
        with self.assertRaisesRegex(
            attribution.AttributionError, "required_license_files"
        ):
            self.discover()
        for inventory in (
            None,
            [],
            {},
            "licenses/MIT.txt",
            [None],
            [1],
            [[]],
            ["licenses/MIT.txt", "licenses/MIT.txt"],
            ["../MIT.txt"],
            ["/licenses/MIT.txt"],
            ["licenses/../MIT.txt"],
            ["licenses\\MIT.txt"],
            ["licenses/sub/MIT.txt"],
            ["licenses/MIT.html"],
            ["licenses/MIT.txt?query"],
            ["licenses/./MIT.txt"],
        ):
            with self.subTest(inventory=inventory):
                self.policy["rust_runtime"] = {
                    **original,
                    "required_license_files": inventory,
                }
                with self.assertRaisesRegex(
                    attribution.AttributionError, "Rust runtime"
                ):
                    self.discover()
        for invalid in (None, [], "runtime"):
            self.policy["rust_runtime"] = invalid
            with self.assertRaisesRegex(
                attribution.AttributionError, "policy must be an object"
            ):
                self.discover()

    def test_runtime_nix_symlinks_preserve_exact_bytes_and_deterministic_hashes(self):
        store = self.root / "nix-store-docs"
        self.docs.rename(store)
        self.docs.symlink_to(store, target_is_directory=True)
        license_store = self.root / "nix-store-license"
        (store / "licenses/MIT.txt").rename(license_store)
        (store / "licenses/MIT.txt").symlink_to(license_store)
        data = self.discover()
        self.assertEqual(data["files"]["COPYRIGHT-library.html"], RUNTIME_REPORT)
        self.assertEqual(data["files"]["licenses/MIT.txt"], MIT.encode())
        self.assertNotIn("COPYRIGHT.html", data["files"])
        graphs = [
            (label, {"manifest_path": str(self.manifest)})
            for label in ("artifact", "guest")
        ]
        snapshots = []
        for name in ("one", "two"):
            output = self.root / name
            output.mkdir()
            with patch.object(attribution, "discover_rust_runtime", return_value=data):
                records, emitted = attribution.include_rust_runtime(
                    output, self.root, graphs, self.policy
                )
            self.assertEqual(len(records), 1)
            self.assertEqual(records[0]["graphs"], ["artifact", "guest"])
            self.assertEqual(records[0]["commit_hash"], RUNTIME_COMMIT)
            self.assertNotIn(str(self.root), json.dumps(records))
            for file in emitted:
                self.assertEqual(
                    file["sha256"],
                    attribution.digest((output / file["path"]).read_bytes()),
                )
            snapshots.append(
                {
                    p.relative_to(output): p.read_bytes()
                    for p in output.rglob("*")
                    if p.is_file()
                }
            )
        self.assertEqual(snapshots[0], snapshots[1])


if __name__ == "__main__":
    unittest.main()
