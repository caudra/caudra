{
  description = "Caudra - the agent harness and meta harness for developers, knowledge workers, and agents";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs =
    {
      nixpkgs,
      crane,
      rust-overlay,
      ...
    }:
    let
      lib = nixpkgs.lib;
      cargoToml = fromTOML (builtins.readFile ./Cargo.toml);
      packageName = cargoToml.package.name;
      version = cargoToml.workspace.package.version;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forEachSystem =
        f:
        lib.genAttrs systems (
          system:
          f system (
            import nixpkgs {
              inherit system;
              overlays = [ (import rust-overlay) ];
            }
          )
        );

      wasmTarget = "wasm32-unknown-unknown";

      # Unwrapped clang: the cc-wrapper adds host flags that the wasm32 backend rejects.
      wasmCompiler =
        pkgs:
        let
          llvm = pkgs.llvmPackages_18;
        in
        {
          CC_wasm32_unknown_unknown = pkgs.writeShellScript "wasm-clang" ''
            exec ${llvm.clang-unwrapped}/bin/clang -resource-dir=${llvm.clang}/resource-root "$@"
          '';
          AR_wasm32_unknown_unknown = "${llvm.bintools-unwrapped}/bin/llvm-ar";
        };

      mkCraneLib =
        pkgs:
        let
          rustToolchain = pkgs.rust-bin.stable."1.100.1".default.override {
            extensions = [
              "rust-src"
              "rust-analyzer"
            ];
            targets = [ wasmTarget ];
          };
        in
        (crane.mkLib pkgs).overrideToolchain rustToolchain;

      mkWorkspaceSrc =
        craneLib:
        lib.cleanSourceWith {
          filter =
            path: type:
            (craneLib.filterCargoSources path type)
            || (builtins.match ".*/vendor/(crossterm|microsandbox-network)/.*" path != null)
            || (builtins.match ".*/caudra-lua/(lua|example|tests/lua)/.*" path != null)
            || (builtins.match ".*/prompts/.*" path != null)
            || (builtins.match ".*/themes/.*" path != null)
            || (builtins.match ".*/caudra-highlight/syntaxes/.*" path != null)
            || (builtins.match ".*/words/.*" path != null)
            || (builtins.match ".*/decisions/questions/.*" path != null)
            || (builtins.match ".*/caudra-(hooks|apps)/(skill|tests/examples)/.*" path != null)
            || (builtins.match ".*/caudra-typst/(skill|templates)/.*" path != null)
            || (builtins.match ".*/caudra-graph/presets/.*" path != null)
            || (builtins.match ".*/caudra-agent/src/code/drawing/(skill/.*|text-metrics\\.json)" path != null)
            || (lib.hasSuffix "/caudra-agent/src/tools/native/computer/SKILL.md" path)
            || (builtins.match ".*/caudra-agent/src/tools/native/html_render/[^/]*\\.css" path != null)
            || (
              builtins.match ".*/caudra-(emil|knowledge-work|mattpocock|pstack)/(upstream|translated|caudra|apps)/.*" path
              != null
            )
            || (builtins.match ".*/docs/(content|examples)/.*" path != null)
            || (lib.hasSuffix "/docs/navigation.json" path)
            || (lib.hasSuffix "/models/bundled.json" path)
            || (lib.hasSuffix "/computer-images/catalog.json" path)
            || (lib.hasSuffix "/computer-images/prepare-home.sh" path)
            || (lib.hasSuffix "/computer-images/prepare-node.sh" path)
            || (lib.hasSuffix "/computer-images/install-node.sh" path)
            || (lib.hasSuffix "/computer-images/restrict-admin.sh" path)
            || (lib.hasSuffix "/computer-images/initial-home.py" path)
            || (lib.hasSuffix "/computer-images/update-system.sh" path)
            || (builtins.match ".*/release-notes/.*" path != null)
            || (builtins.match ".*\\.(js|mjs|ts)" path != null)
            || (builtins.match ".*/workcell/.*/(queries|rules.*|fixtures|evals)/.*" path != null)
            || (builtins.match ".*/caudra-serve/(web|src/placeholder)/.*" path != null)
            || (builtins.match ".*/scripts/.*" path != null)
            || (builtins.match ".*/THIRD_PARTY_LICENSES/.*" path != null)
            || (builtins.match ".*/(LICENSE[^/]*|COPYING[^/]*|NOTICE[^/]*|THIRD_PARTY[^/]*)" path != null)
            || (lib.hasSuffix ".lua" path);
          src = lib.cleanSource ./.;
        };

      mkWorkspaceDummySrc =
        craneLib:
        craneLib.mkDummySrc {
          src = mkWorkspaceSrc craneLib;
          extraDummyScript = ''
            rm -rf "$out/vendor/crossterm"
            cp -r ${./vendor/crossterm} "$out/vendor/crossterm"
            rm -rf "$out/vendor/microsandbox-network"
            cp -r ${./vendor/microsandbox-network} "$out/vendor/microsandbox-network"
          '';
        };

      materializeVendor = vendor: ''
        cp -rL ${vendor} "$out"
        chmod -R u+w "$out"
        substituteInPlace "$out/config.toml" \
          --replace-fail "${vendor}" "$out"
      '';

      cargoLockParsed = builtins.fromTOML (builtins.readFile ./Cargo.lock);

      # Exact Cargo.lock source strings (with fragment) of all git deps
      gitDepSources = lib.unique (
        builtins.filter (lib.hasPrefix "git+") (map (p: p.source or "") cargoLockParsed.package)
      );

      # Fixed-output fetches for git deps: cold evals skip full-history
      # builtins.fetchGit clones, and CI gets substitutable cache hits instead.
      # Keys embed the dep's tag/rev and locked commit, so a dep bump changes
      # the key itself: replace the old key with the new Cargo.lock source
      # string, set the hash to "", rebuild, and paste the hash from the error.
      # The `git-dep-hashes` CI check names both the key to add and the stale
      # key to remove.
      #
      # Two failure modes:
      # - Missing key (dep bumped, flake not yet updated): crane falls back
      #   to fetchGit with an eval warning. Nothing breaks; cold evals are
      #   just slower until the key and its hash are added.
      # - Wrong hash for an existing key: the build fails with a hash
      #   mismatch that prints the real hash. This is both the recovery
      #   path for updates and a hard stop if pinned content ever changes.
      gitDepHashes = {
        "git+https://github.com/tensorninja/tla-rs?rev=807f334a2825cd6f225fc9a61870d1ab6e4acd86#807f334a2825cd6f225fc9a61870d1ab6e4acd86" =
          "sha256-PjuAUIedfnuk9I3rYzWjbqhdirzmyJBQWnbmbJKhVm4=";
        "git+https://github.com/hyperium/h3?rev=43745ad87e95b0c035ac9c547aad467303213425#43745ad87e95b0c035ac9c547aad467303213425" =
          "sha256-Dmz2HcEkIdypr3HVG4SlSwTu+e00psQVB9SUoCsXZ7Q=";
        "git+https://github.com/superradcompany/libkrun?rev=39d0e41dfead1cecda876799d7a2c4c8fc9cf55a#39d0e41dfead1cecda876799d7a2c4c8fc9cf55a" =
          "sha256-jPerucCEfQoAhgjXsoGAJV6qYilH7OGNxGqEUGcK6yo=";
        "git+https://github.com/superradcompany/microsandbox?rev=b9932fce56ab061cce5c7e5e22d5bfb5add164a3#b9932fce56ab061cce5c7e5e22d5bfb5add164a3" =
          "sha256-FfdhNHlaLuzYDntUO5FSeiJZwXDtxyGPIDVgdBvvCe4=";
        "git+https://github.com/oxc-project/oxc?rev=63228730a6f9ce14b871cd6cc2c70e90c5aa0c56#63228730a6f9ce14b871cd6cc2c70e90c5aa0c56" =
          "sha256-t/eaEqp9fPfPw85nKCN4VB11rokVZ3AWA7F4fkrrEoI=";
      };

      missingGitDepHashes = builtins.filter (s: !(builtins.hasAttr s gitDepHashes)) gitDepSources;

      staleGitDepHashes = builtins.filter (k: !(builtins.elem k gitDepSources)) (
        builtins.attrNames gitDepHashes
      );

      gitDepHashDrift =
        lib.optionalString (missingGitDepHashes != [ ]) ''
          missing entries (add with hash "", rebuild, paste the hash from the error):
            ${lib.concatStringsSep "\n  " missingGitDepHashes}
        ''
        + lib.optionalString (staleGitDepHashes != [ ]) ''
          stale entries (remove):
            ${lib.concatStringsSep "\n  " staleGitDepHashes}
        '';

      webDir = ./caudra-serve/web;
      webLock = webDir + "/bun.lock";
      webPatches = webDir + "/patches";
      # The node_modules `bun install` fetches and patches for the web UI, for
      # every OS and CPU so one hash fits every system. The name carries the
      # hashes of the lock and of the patches, so editing either changes the
      # output path and the stale hash fails the build with the real one: set
      # this to it.
      webUiDepsHash = "sha256-NRhJkPNBJMyuV3ZCwpb61kVp+WoI5xiPOH+jFrLZ/TI=";
      webUiFeatures = "--features caudra-serve/web-ui";
    in
    {
      packages = forEachSystem (
        system: pkgs:
        let
          craneLib = mkCraneLib pkgs;
          workspaceSrc = mkWorkspaceSrc craneLib;
          # Own Cargo.lock outside the workspace, like scripts/build-js-guest.py.
          jsGuestSrc = craneLib.cleanCargoSource ./workcell/crates/js-guest;
          jsGuestVendorDeps = craneLib.vendorCargoDeps { src = jsGuestSrc; };
          jsGuestAttributionVendor = pkgs.runCommandLocal "js-guest-attribution-vendor" { } (
            materializeVendor jsGuestVendorDeps
          );
          jsGuest = craneLib.buildPackage (
            wasmCompiler pkgs
            // {
              pname = "workcell-js-guest";
              version = "0.1.0";
              src = jsGuestSrc;
              cargoVendorDir = jsGuestVendorDeps;
              strictDeps = true;
              doCheck = false;
              CARGO_BUILD_TARGET = wasmTarget;
              cargoExtraArgs = "--locked";
              preBuild = ''
                export CFLAGS_wasm32_unknown_unknown="-ffile-prefix-map=$PWD=/guest"
                export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="--remap-path-prefix=$PWD=/guest"
              '';
              installPhaseCommand = ''
                mkdir -p $out
                cp target/${wasmTarget}/release/workcell_js_guest.wasm $out/js-guest.wasm
              '';
            }
          );

          # Own Cargo.lock outside the workspace. scripts/build-syntax-guest.py runs the build, so its
          # links override, C flags and import check live in one place. The guest compiles C from
          # c/ and includes the syntax runtime's abi.rs, which cleanCargoSource would drop.
          syntaxGuestVendorDeps = craneLib.vendorCargoDeps {
            cargoLock = ./workcell/crates/syntax-guest/Cargo.lock;
          };
          syntaxGuestAttributionVendor = pkgs.runCommandLocal "syntax-guest-attribution-vendor" { } (
            materializeVendor syntaxGuestVendorDeps
          );
          syntaxGuest = craneLib.mkCargoDerivation (
            wasmCompiler pkgs
            // {
              pname = "workcell-syntax-guest";
              version = "0.1.0";
              src = lib.fileset.toSource {
                root = ./.;
                fileset = lib.fileset.unions [
                  ./workcell/crates/syntax-guest
                  ./workcell/crates/syntax-runtime/src/abi.rs
                  ./scripts/build-syntax-guest.py
                  ./scripts/wasm_guest_build.py
                ];
              };
              cargoArtifacts = null;
              doInstallCargoArtifacts = false;
              cargoVendorDir = syntaxGuestVendorDeps;
              nativeBuildInputs = [ pkgs.python3 ];
              strictDeps = true;
              doCheck = false;
              buildPhaseCargoCommand = ''
                python3 scripts/build-syntax-guest.py --root "$PWD/guest" --target-dir "$PWD/target"
              '';
              installPhaseCommand = ''
                mkdir -p $out
                cp guest/syntax-guest.wasm $out/syntax-guest.wasm
              '';
            }
          );

          # The pinned tarball scripts/build-js-guest.py fetches, gzipped the same way.
          typescriptJs =
            pkgs.runCommandLocal "typescript-js-5.9.3"
              {
                src = pkgs.fetchurl {
                  url = "https://registry.npmjs.org/typescript/-/typescript-5.9.3.tgz";
                  hash = "sha256-EOEIyc99Xyh5BT3/GFFftAWr8szvY+qvAX2cVxaHodM=";
                };
              }
              ''
                mkdir $out
                tar -xzOf $src package/lib/typescript.js | gzip -9n > $out/typescript.js.gz
              '';

          # The pinned guest agent scripts/fetch-msb-agentd.py fetches, for the build's CPU.
          msbAgentd =
            let
              arch = pkgs.stdenv.hostPlatform.parsed.cpu.name;
              hashes = {
                x86_64 = "sha256-XoCKyhRxahZzNydvNaixYv5YPsz5agiq0OLQkHSQxqY=";
                aarch64 = "sha256-+1tPKTd5NatlcTXqvQj46JyoH5dV8ULYdPWx6cmzVt8=";
              };
            in
            pkgs.fetchurl {
              url = "https://github.com/superradcompany/microsandbox/releases/download/v0.8.5/agentd-${arch}";
              hash = hashes.${arch};
            };

          vendorDeps = craneLib.vendorCargoDeps {
            src = workspaceSrc;
            outputHashes = gitDepHashes;
            overrideVendorGitCheckout =
              _: drv:
              drv.overrideAttrs (previous: {
                postInstall = (previous.postInstall or "") + ''
                  cargo metadata --offline --format-version 1 --no-deps |
                    jq -r '.packages[] | [.manifest_path, (.name + "-" + .version)] | @tsv' |
                    while IFS=$'\t' read -r manifest package; do
                      if [ -f "$out/$package/Cargo.toml" ]; then
                        cmp <(crane-resolve-workspace-inheritance "$manifest") "$out/$package/Cargo.toml" || exit 1
                        cp "$manifest" "$out/$package/Cargo.toml.orig"
                      fi
                    done
                '';
              });
          };
          cargoVendorDir = pkgs.runCommandLocal "vendor-cargo-deps" { } (materializeVendor vendorDeps);

          webUiDeps = pkgs.stdenvNoCC.mkDerivation {
            pname = "caudra-web-ui-deps";
            version = builtins.substring 0 16 (
              builtins.hashString "sha256" (
                lib.concatMapStrings (builtins.hashFile "sha256") (
                  [ webLock ] ++ lib.filesystem.listFilesRecursive webPatches
                )
              )
            );
            src = lib.fileset.toSource {
              root = webDir;
              fileset = lib.fileset.unions [
                (webDir + "/package.json")
                webLock
                (webDir + "/bunfig.toml")
                webPatches
              ];
            };
            nativeBuildInputs = [ pkgs.bun ];
            impureEnvVars = lib.fetchers.proxyImpureEnvVars;
            SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
            dontConfigure = true;
            buildPhase = ''
              runHook preBuild
              export HOME="$TMPDIR"
              bun --no-env-file install --frozen-lockfile --ignore-scripts --no-progress \
                --cpu='*' --os='*'
              runHook postBuild
            '';
            installPhase = ''
              cp -r node_modules $out
            '';
            dontFixup = true;
            outputHashMode = "recursive";
            outputHash = webUiDepsHash;
          };

          webUi = pkgs.stdenvNoCC.mkDerivation {
            pname = "caudra-web-ui";
            inherit version;
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                webDir
                ./Cargo.toml
                ./caudra-serve/src/stamp.rs
                ./scripts/web-ui-stamp.py
              ];
            };
            nativeBuildInputs = [
              pkgs.bun
              pkgs.python3
            ];
            dontConfigure = true;
            buildPhase = ''
              runHook preBuild
              export HOME="$TMPDIR"
              cp -r ${webUiDeps} caudra-serve/web/node_modules
              chmod -R u+w caudra-serve/web/node_modules
              (cd caudra-serve/web && bun --no-env-file --bun run build)
              python3 scripts/web-ui-stamp.py caudra-serve/web/dist
              runHook postBuild
            '';
            installPhase = ''
              cp -r caudra-serve/web/dist $out
            '';
          };

          commonArgs = {
            nativeBuildInputs = with pkgs; [
              pkg-config
              perl
              python3
            ];
            buildInputs = with pkgs; [
              openssl
              stdenv.cc.cc.lib
            ];
            inherit cargoVendorDir;
            WORKCELL_BASH_EXECUTABLE = "${pkgs.bash}/bin/bash";
            WORKCELL_JS_GUEST_WASM = "${jsGuest}/js-guest.wasm";
            WORKCELL_SYNTAX_GUEST_WASM = "${syntaxGuest}/syntax-guest.wasm";
            WORKCELL_TYPESCRIPT_JS_GZ = "${typescriptJs}/typescript.js.gz";
            MSB_EMBED_AGENTD_PATH = "${msbAgentd}";
            CARGO_PROFILE_RELEASE_STRIP = "none";
          };

          cargoArtifacts = craneLib.buildDepsOnly (
            commonArgs
            // {
              pname = "${packageName}-deps";
              inherit version;
              dummySrc = mkWorkspaceDummySrc craneLib;
              cargoExtraArgs = "--locked ${webUiFeatures}";
            }
          );
        in
        {
          js-guest = jsGuest;
          syntax-guest = syntaxGuest;
          typescript-js = typescriptJs;
          web-ui = webUi;
          default = craneLib.buildPackage (
            commonArgs
            // {
              pname = packageName;
              inherit version;
              src = workspaceSrc;
              cargoArtifacts = cargoArtifacts;
              cargoExtraArgs = "--locked --package ${packageName} ${webUiFeatures}";
              CAUDRA_WEB_UI_DIST = "${webUi}";
              outputs = [
                "out"
                "debug"
              ];
              # Each guest graph resolves from its own lockfile, so point its directory at its vendor.
              postBuild = ''
                mkdir -p workcell/crates/js-guest/.cargo workcell/crates/syntax-guest/.cargo
                cp ${jsGuestAttributionVendor}/config.toml workcell/crates/js-guest/.cargo/config.toml
                cp ${syntaxGuestAttributionVendor}/config.toml workcell/crates/syntax-guest/.cargo/config.toml
                ln -s ${webUiDeps} caudra-serve/web/node_modules
                CARGO_NET_OFFLINE=true python3 scripts/build-attribution.py \
                  --manifest-path Cargo.toml --package ${packageName} --features web-ui \
                  --target ${pkgs.stdenv.hostPlatform.rust.rustcTarget} \
                  --output-dir licenses
                test -s licenses/manifest.json
              '';
              installPhaseCommand = ''
                mkdir -p $out/bin $debug/bin
                mkdir -p $out/share/licenses $debug/share/licenses
                cp -r licenses $out/share/licenses/caudra
                ln -s $out/share/licenses/caudra $debug/share/licenses/caudra
                cp target/release/caudra $debug/bin/caudra
                cp target/release/caudra $out/bin/caudra
                $STRIP $out/bin/caudra
              '';
              dontStrip = true;
              postFixup = lib.optionalString (system == "aarch64-darwin") ''
                python3 scripts/sign-macos.py "$out/bin/caudra"
                python3 scripts/sign-macos.py --verify "$out/bin/caudra"
              '';
              doCheck = false;
              doInstallCheck = true;
              # The smoke run builds HTTP clients, which refuse to start without CA certificates.
              SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
              installCheckPhase = ''
                runHook preInstallCheck
                HOME="$(mktemp -d "$TMPDIR/caudra.XXXXXXXX")"
                export HOME
                export XDG_CONFIG_HOME="$HOME/config"
                export XDG_DATA_HOME="$HOME/data"
                export XDG_STATE_HOME="$HOME/state"
                export XDG_CACHE_HOME="$HOME/cache"
                export XDG_RUNTIME_DIR="$HOME/runtime"
                mkdir -m 700 "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" \
                  "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"
                if ! smoke_output="$(OPENAI_API_KEY=release-smoke \
                  "$out/bin/caudra" --model openai/gpt-5.1 tools --enabled-only --names 2>&1)"; then
                  printf '%s\n' "$smoke_output" >&2
                  exit 1
                fi
                if ! printf '%s\n' "$smoke_output" | grep -qx code; then
                  printf '%s\n' "$smoke_output" >&2
                  exit 1
                fi
                python3 scripts/serve-smoke.py "$out/bin/caudra"
                runHook postInstallCheck
              '';
            }
          );
        }
      );

      checks = forEachSystem (
        system: pkgs: {
          vendor-attribution =
            let
              vendor = pkgs.runCommandLocal "attribution-vendor-fixture" { } ''
                mkdir -p "$out/package/src" "$out/package/ancillary" "$out/sources"
                printf '[package]\nname = "dependency"\nversion = "1.0.0"\n' > "$out/package/Cargo.toml"
                printf 'pub fn dependency() {}\n' > "$out/package/src/lib.rs"
                printf 'Copyright fixture authors\n' > "$out/package/ancillary/notice.txt"
                printf '\000\377ancillary source\n' > "$out/package/ancillary/payload.dat"
                ln -s "$out/package/ancillary/notice.txt" "$out/package/NOTICE"
                ln -s "$out/package" "$out/sources/dependency-1.0.0"
                ln -s "$out/sources" "$out/registry"
                printf '[source.fixture]\ndirectory = "%s/registry"\n' "$out" > "$out/config.toml"
              '';
              materialized = pkgs.runCommandLocal "attribution-vendor-materialized" { } (
                materializeVendor vendor
              );
            in
            pkgs.runCommandLocal "check-vendor-attribution" { nativeBuildInputs = [ pkgs.python3 ]; } ''
              python3 - <<'PY'
              import importlib.util
              from pathlib import Path
              import tarfile
              import tomllib

              spec = importlib.util.spec_from_file_location("attribution", "${./scripts/build-attribution.py}")
              attribution = importlib.util.module_from_spec(spec)
              spec.loader.exec_module(attribution)
              original = Path("${vendor}")
              vendor = Path("${materialized}")
              config = (vendor / "config.toml").read_text()
              registry = Path(tomllib.loads(config)["source"]["fixture"]["directory"])
              assert registry == vendor / "registry"
              assert str(original) not in config
              attribution.files(vendor)
              crate = registry / "dependency-1.0.0"
              assert {p.relative_to(crate).as_posix() for p in attribution.license_files(crate)} == {
                  "NOTICE", "ancillary/notice.txt"
              }
              archive = Path("source.tar.gz")
              attribution.source_archive(crate, archive)
              with tarfile.open(archive) as source:
                  assert set(source.getnames()) == {
                      "Cargo.toml", "NOTICE", "src/lib.rs", "ancillary/notice.txt", "ancillary/payload.dat"
                  }
                  for member in source:
                      assert source.extractfile(member).read() == (original / "package" / member.name).read_bytes()
              PY
              touch $out
            '';
          dummy-src =
            let
              dummySrc = mkWorkspaceDummySrc (mkCraneLib pkgs);
            in
            pkgs.runCommandLocal "check-dummy-src" { } ''
              diff -r ${./vendor/crossterm} ${dummySrc}/vendor/crossterm
              diff -r ${./vendor/microsandbox-network} ${dummySrc}/vendor/microsandbox-network
              touch $out
            '';
          git-dep-hashes =
            if missingGitDepHashes == [ ] && staleGitDepHashes == [ ] then
              pkgs.runCommandLocal "git-dep-hashes" { } "touch $out"
            else
              builtins.throw ''
                flake.nix gitDepHashes is out of sync with Cargo.lock git sources:
                ${gitDepHashDrift}'';
          fmt =
            pkgs.runCommandLocal "check-nix-format"
              {
                nativeBuildInputs = [ pkgs.nixfmt ];
                src = lib.cleanSource ./.;
              }
              ''
                find "$src" -type d -name fixtures -prune -o \
                  -name '*.nix' -type f -exec nixfmt --check {} +
                touch $out
              '';
        }
      );

      devShells = forEachSystem (
        _: pkgs:
        let
          craneLib = mkCraneLib pkgs;
          certs = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
          # scripts/fuzz-grammars.py looks for clang-18 first. The wrapped clang's resource root
          # carries compiler-rt, so libFuzzer and the sanitizers link, and the names leave cc alone.
          fuzzCompiler =
            name: tool:
            pkgs.writeShellScriptBin name ''
              exec ${pkgs.llvmPackages_18.clang}/bin/${tool} "$@"
            '';
        in
        {
          default = craneLib.devShell (
            wasmCompiler pkgs
            // {
              packages = with pkgs; [
                bash
                cargo-machete
                cargo-nextest
                git
                gnumake
                openssl
                perl
                pkg-config
                python3
                ripgrep
                ruff
                stylua
                ty
                (fuzzCompiler "clang-18" "clang")
                (fuzzCompiler "clang++-18" "clang++")
              ];

              SSL_CERT_FILE = certs;
              NIX_SSL_CERT_FILE = certs;

              LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [
                pkgs.stdenv.cc.cc.lib
              ];
            }
          );
        }
      );

      formatter = forEachSystem (_: pkgs: pkgs.nixfmt);
    };
}
