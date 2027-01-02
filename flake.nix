{
  description = "Tonk";

  inputs = {
    crane.url = "github:ipetkov/crane";
    dialog-db-src = {
      url = "github:dialog-db/dialog-db/00e480c6edd9532fb0eb6e4f47a0eeb57594a1e7";
      flake = false;
    };
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixpkgs-chromedriver.url = "github:NixOS/nixpkgs/master";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nix-filter.url = "github:numtide/nix-filter";
    wrangler-flake = {
      url = "github:emrldnix/wrangler";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      crane,
      dialog-db-src,
      nixpkgs,
      nixpkgs-chromedriver,
      flake-utils,
      rust-overlay,
      nix-filter,
      wrangler-flake,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [
            (import rust-overlay)
            (import ./nix/esbuild.nix)
            (
              final: prev:
              prev.lib.optionalAttrs prev.stdenv.isDarwin {
                # Remove when nixpkgs remarshal passes with Python 3.14 on Darwin.
                remarshal = final.python313Packages.remarshal;
              }
            )
          ];
        };
        filter = nix-filter.lib;

        # We get wrangler from a 3P crate because nixpkgs#wrangler lags
        # the latest release. Neither it nor nixpkgs' builds on a Mac: both
        # die in pnpm's tsup step with "EBADF: bad file descriptor" inside
        # the build sandbox, and neither has a Darwin cache, which left
        # every dev shell unopenable there. Only the publish workflow, on
        # Linux, runs wrangler, so a Mac shell gets a shim that fetches the
        # same release through npx on first use instead of a store build.
        wrangler =
          if pkgs.stdenv.isLinux then
            wrangler-flake.packages.${system}.wrangler
          else
            pkgs.writeShellScriptBin "wrangler" ''
              exec ${pkgs.nodejs}/bin/npx --yes wrangler@${
                wrangler-flake.packages.${system}.wrangler.version or "4.128.0"
              } "$@"
            '';

        # The official PostHog CLI moves faster than nixpkgs. Pin its release
        # archives directly so `posthog-cli login` and the API client are
        # reproducible on every system this flake supports.
        posthogCliVersion = "0.16.0";
        posthogCliRelease =
          {
            x86_64-linux = {
              target = "x86_64-unknown-linux-gnu";
              hash = "sha256-9ucLvHdq8B6UxLEy7BDDtlljY/UBrR+pSx/qgjNlg1w=";
            };
            aarch64-linux = {
              target = "aarch64-unknown-linux-gnu";
              hash = "sha256-zgSh26cn4Ty7IZ1Ua/yKO2JGrAk2Lmywu4VTJ03Sjgg=";
            };
            x86_64-darwin = {
              target = "x86_64-apple-darwin";
              hash = "sha256-lfG8QsSq+ywwMUkQEeUMsUbo5cKCnIr6K3obsQrKa1k=";
            };
            aarch64-darwin = {
              target = "aarch64-apple-darwin";
              hash = "sha256-J4rAW5COg4jXbvPjnEcipYN7Rc0mXEmgVURj36DqVnI=";
            };
          }
          .${system};
        posthogCli = pkgs.stdenvNoCC.mkDerivation {
          pname = "posthog-cli";
          version = posthogCliVersion;
          src = pkgs.fetchurl {
            url = "https://github.com/PostHog/posthog/releases/download/posthog-cli%2Fv${posthogCliVersion}/posthog-cli-${posthogCliRelease.target}.tar.gz";
            hash = posthogCliRelease.hash;
          };
          nativeBuildInputs = pkgs.lib.optionals pkgs.stdenv.isLinux [ pkgs.autoPatchelfHook ];
          buildInputs = pkgs.lib.optionals pkgs.stdenv.isLinux [
            pkgs.stdenv.cc.cc.lib
            pkgs.zlib
          ];
          installPhase = ''
            runHook preInstall
            install -Dm755 posthog-cli $out/bin/posthog-cli
            mkdir -p $out/lib
            cp -R lib/. $out/lib/
            install -Dm644 LICENSE $out/share/licenses/posthog-cli/LICENSE
            runHook postInstall
          '';
          dontStrip = true;
        };

        chromedriverDarwin = nixpkgs-chromedriver.legacyPackages.${system}.chromedriver;

        # Common build inputs for all dev shells
        commonBuildInputs =
          with pkgs;
          [
            binaryen
            caddy
            cachix
            cargo-nextest
            esbuild
            imagemagick
            jq
            mdbook
            mdbook-mermaid
            python3
            tailwindcss_4
            trunk
            worker-build
          ]
          ++ lib.optionals stdenv.isLinux [
            # Linux-specific inputs
            openssl
            pkg-config
            dbus
            chromium
            chromedriver
          ];

        # Import rust helpers
        rustHelpers = import ./nix/rust.nix {
          inherit pkgs filter crane;
          buildInputs = commonBuildInputs;
          workspaceRoot = ./.;
        };

        inherit (rustHelpers)
          buildCrate
          buildStaticCrate
          buildWasmCrate
          buildTrunkCrate
          buildTestArchive
          cargoChecks
          rustToolchain
          wasm-bindgen-cli
          ;

        wbg-pool = import ./nix/wbg-pool.nix {
          inherit
            pkgs
            crane
            nix-filter
            rustToolchain
            dialog-db-src
            ;
        };

        # PostHog project API key, baked into release binaries at compile
        # time (rust/tonk-analytics reads it via option_env!). Project API
        # keys are public-by-design client keys, so committing one here is
        # fine. An empty string compiles analytics to a no-op. The EU
        # ingestion host is the crate default, so no host var is needed.
        # See docs/telemetry.md.
        posthogKey = "phc_dPEh0Tb5GFMZtykYV6Yg8VEHqJeAutrL7frEMYKmRuW";

        # When the commit was made, in seconds: which of two builds has the
        # later library (rust/tonk-library/build.rs). The sandbox has no git
        # to ask. Only what is deployed or released takes it, for it makes
        # each commit a build of its own.
        commitTime = toString self.lastModified;

        # The browser app and the access service, as Wrangler deploys them.
        cloudflareArtifacts =
          ui:
          buildWasmCrate {
            pname = "tonk-cloudflare-assets";
            buildPhase = ''
              mkdir -p ./build
              cp -r ${self.packages.${system}.tonk-access-service} ./build/tonk-access-service
              cp -r ${ui} ./build/tonk-ui
            '';
            installPhase = ''
              mkdir -p $out
              cp -r ./build/* $out/
            '';
          };

        # Takes the service worker's wasm apart, by what a browser runs for a
        # first page. Chromium is built for Linux only; elsewhere the worker
        # stays one file, which works the same and is slower to arrive.
        splitWorker = pkgs.lib.optionalString pkgs.stdenv.isLinux ''
          CHROME=${pkgs.chromium}/bin/chromium \
          FONTCONFIG_FILE=${pkgs.makeFontsConf { fontDirectories = [ pkgs.liberation_ttf ]; }} \
          WASM_OPT_BIN=${pkgs.binaryen}/bin/wasm-opt \
          WASM_SPLIT_BIN=${pkgs.binaryen}/bin/wasm-split \
          ${pkgs.nodejs}/bin/node ${./rust/tonk-ui/scripts}/split-worker.mjs "$out"
        '';

        # `package`, said to be a release (rust/dialog-reactor/src/trial.rs).
        # Its dependencies are built once for both.
        asRelease = package: package.overrideAttrs { TONK_BUILD = "release"; };

        # Rewrite Nix store libiconv to the macOS system equivalent
        # so the binary works on machines without Nix installed
        darwinBinaryFixup = pkgs.lib.optionalString pkgs.stdenv.isDarwin ''
          for bin in $out/bin/*; do
            if [ -f "$bin" ]; then
              NIX_ICONV=$(otool -L "$bin" | grep '/nix/store.*libiconv' | awk '{print $1}' || true)
              if [ -n "$NIX_ICONV" ]; then
                install_name_tool -change "$NIX_ICONV" /usr/lib/libiconv.2.dylib "$bin"
              fi
              /usr/bin/codesign --force --sign - "$bin"
            fi
          done
        '';

        # Include the Rust toolchain in build inputs for dev shells
        devShellBuildInputs = commonBuildInputs ++ [
          pkgs.cachix
          # Devshell only: `commonBuildInputs` becomes nativeBuildInputs
          # for every crate derivation, so a release tool in there would
          # change 34 hashes and force a cold cache rebuild.
          pkgs.cargo-release
          pkgs.nodejs
          posthogCli
          wrangler
          rustToolchain
          wasm-bindgen-cli
          wbg-pool
        ];

        devShellEnvVars =
          with pkgs;
          {
            # These *_BIN envvars are an implicit part of the `worker-build` API
            # Noting that successfully building inside the Nix sandbox depends on
            # specific version ranges of `wasm-bindgen-cli`, `esbuild` and the Cargo
            # `web-sys` crate.
            "WASM_BINDGEN_BIN" = "${wasm-bindgen-cli}/bin/wasm-bindgen";
            "ESBUILD_BIN" = "${esbuild}/bin/esbuild";
            "WASM_OPT_BIN" = "${binaryen}/bin/wasm-opt";
            "WBG_POOL_FALLBACK_RUNNER" = "${wasm-bindgen-cli}/bin/wasm-bindgen-test-runner";
            # Pooled tests run in sibling tabs. Keep Chrome from stretching
            # their millisecond-scale DOM polling timers to one second when a
            # tab is not foregrounded, which otherwise trips the runner's
            # per-test timeout under full-suite concurrency.
            "WBG_POOL_BROWSER_ARGS" =
              "--disable-background-timer-throttling --disable-backgrounding-occluded-windows --disable-renderer-backgrounding";
          }
          // lib.optionalAttrs stdenv.isLinux {
            "CHROME" = "${chromium}/bin/chromium";
            "CHROMEDRIVER" = "${chromedriver}/bin/chromedriver";
            "WBG_POOL_NO_SANDBOX" = "1";
          }
          // lib.optionalAttrs stdenv.isDarwin {
            "CHROMEDRIVER" = "${chromedriverDarwin}/bin/chromedriver";
            "WBG_POOL_BROWSER" = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
          };

        # Import menu helpers (e.g., colorful Tonk Shell commands)
        menuHelpers = (import ./nix/menu.nix { inherit pkgs chromedriverDarwin; });

        inherit (menuHelpers) makeMenu makeDevShellHook menuTestCommand;

        # The native suites also build as three archives, one per CI runner.
        # The single archive kept all four cores busy for most of its build,
        # so only more runners shorten it. `rest` excludes rather than lists
        # packages, so a new crate lands there by default.
        nativeTestGroups = {
          # Its tests are all in the library: the two files beside it need
          # `native-host`, which `mcp.yml` builds. Without `--lib` the library
          # is compiled for them a second time, at once with its tests, and
          # the two don't fit in a runner's memory.
          worker = "--package tonk-worker --lib";
          cli = "--package tonk-cli";
          rest = "--workspace --exclude tonk-ui --exclude tonk-core --exclude tonk-worker --exclude tonk-cli";
        };
        # Each variant's profile, as in the whole-workspace archives below.
        nativeTestProfiles = {
          debug = "test";
          release = "release-test";
          ci = "ci-test";
        };
        forNativeTestGroups =
          f:
          pkgs.lib.concatMapAttrs (
            variant: profile:
            pkgs.lib.mapAttrs' (group: selection: f variant profile group selection) nativeTestGroups
          ) nativeTestProfiles;
        nativeGroupPackages = forNativeTestGroups (
          variant: profile: group: selection:
          pkgs.lib.nameValuePair "tests-native-${variant}-${group}" (buildTestArchive {
            name = "native-${variant}-${group}";
            inherit profile;
            args = "${selection} --features integration-tests";
          })
        );
        nativeGroupCommands = forNativeTestGroups (
          variant: _: group: _:
          pkgs.lib.nameValuePair "test:native:${variant}:${group}" (menuTestCommand {
            description = "Native ${variant} tests, ${group} group (one CI runner's share)";
            package = "tests-native-${variant}-${group}";
          })
        );

        commands = {
          "build:web" = {
            description = "Build the Tonk web application";
            command = "nix build .#tonk-ui";
          };
          "dev:storybook" = {
            description = "Serve the visual product Storybook at http://127.0.0.1:4173/docs/storybook/app/";
            command = ''
              ${pkgs.python3}/bin/python3 docs/storybook/scripts/build.py --check
              exec ${pkgs.python3}/bin/python3 -m http.server 4173 --bind 127.0.0.1
            '';
          };
          "dev:web" = {
            description = "Start a dev server with a local access service and its sockets (set UCAN_ENDPOINT to proxy /ucan/ to a remote instead)";
            command = ''
              # Resolve the /ucan/ sync backend. By default, spin up a local,
              # blob-aware access service: the native `tonk-access-local` helper
              # mirrors the deployed Cloudflare Worker over a local in-memory S3,
              # so local dev never depends on a deployed service being in sync
              # with this checkout (a stale remote rejects newer commands — e.g.
              # blob import — with a 403). Set UCAN_ENDPOINT to point /ucan/ at a
              # real remote (staging, prod, a teammate's tunnel) instead.
              ACCESS_PID=""
              SHORTCUT_ORIGIN=""
              if [ -n "''${UCAN_ENDPOINT:-}" ]; then
                ENDPOINT="$UCAN_ENDPOINT"
                echo "dev:web: proxying /ucan/ to $ENDPOINT (from UCAN_ENDPOINT)"
              else
                echo "dev:web: starting a local access service (set UCAN_ENDPOINT to use a remote)..."
                ACCESS_LOG="$(mktemp)"
                # Activation links must open on the page origin (trunk),
                # not on the access service's own port, or the /activate
                # route 404s.
                export ACCESS_PUBLIC_ORIGIN="http://localhost:''${TRUNK_SERVE_PORT:-8080}"
                # Regular runs are ephemeral: the access service keeps its
                # state in memory and a restart starts clean. Export
                # ACCESS_STATE_DIR (e.g. "$PWD/.tonk-dev/access") before
                # dev:web to persist customers, the service key, and a
                # blob snapshot between runs — without it, restarting the
                # service orphans every client holding credentials
                # against it, so clear site data after a restart.
                if [ -n "''${ACCESS_STATE_DIR:-}" ]; then
                  mkdir -p "$ACCESS_STATE_DIR"
                  echo "dev:web: persisting access-service state in $ACCESS_STATE_DIR"
                fi
                # stdout carries the `ACCESS_SERVICE_URL=` line; stderr (build
                # progress) stays on the terminal.
                cargo run --bin tonk-access-local --features helpers >"$ACCESS_LOG" &
                ACCESS_PID=$!
                ENDPOINT=""
                tries=0
                while [ "$tries" -lt 600 ]; do
                  ENDPOINT="$(sed -n 's|^ACCESS_SERVICE_URL=||p' "$ACCESS_LOG" 2>/dev/null | head -n1)"
                  if [ -n "$ENDPOINT" ]; then
                    break
                  fi
                  if ! kill -0 "$ACCESS_PID" 2>/dev/null; then
                    echo "dev:web: the local access service exited before printing its URL" >&2
                    exit 1
                  fi
                  tries=$((tries + 1))
                  sleep 0.5
                done
                if [ -z "$ENDPOINT" ]; then
                  echo "dev:web: timed out waiting for the local access service" >&2
                  kill "$ACCESS_PID" 2>/dev/null || true
                  exit 1
                fi
                # `/@` (the invite shortcut) is served by this same process, so
                # it proxies to the same origin. Kept before `/ucan/` is
                # appended to $ENDPOINT.
                SHORTCUT_ORIGIN="$ENDPOINT"
                ENDPOINT="$ENDPOINT/ucan/"
                # Activation emails are captured, never sent, so sign-up is
                # only completable if the links reach the terminal.
                tail -f "$ACCESS_LOG" | grep --line-buffered "ACCESS_ACTIVATION_EMAIL" &
                echo "dev:web: local access service ready; proxying /ucan/ and /@ to $SHORTCUT_ORIGIN"
              fi
              # Serve the user guide at /guide/ via mdbook's own live-reload
              # server, proxied by trunk (see the [[proxies]] entry in
              # Trunk.toml).
              #
              # Call mdbook and mdbook-mermaid by absolute nix-store path. A
              # `~/.cargo/bin/mdbook` on PATH would otherwise shadow the nix
              # one, and a version-mismatched mdbook driving the mermaid
              # preprocessor silently kills `mdbook serve` mid-session.
              # Putting the matched mermaid binary first on PATH lets mdbook
              # find the preprocessor without disturbing the rest of PATH.
              #
              # Reclaim port 3001 from any mdbook left by a previous run,
              # otherwise the new mdbook fails to bind and /guide/ goes dead.
              GUIDE_PORT=3001
              pkill -f "mdbook serve ./guide" 2>/dev/null || true
              PATH="${pkgs.mdbook-mermaid}/bin:$PATH" \
                ${pkgs.mdbook}/bin/mdbook serve ./guide --port "$GUIDE_PORT" --hostname 127.0.0.1 &
              GUIDE_PID=$!

              # Trunk takes only one `--proxy-backend`, and its TOML proxies do
              # not interpolate, so `/@` (the invite shortcut) cannot be written
              # into Trunk.toml — the access service's port is only known now.
              # Generate a config that appends it, next to the original so the
              # relative `watch` / target paths still resolve.
              #
              # `no_redirect` (underscore; the hyphen spelling is ignored) hands
              # the shortcut's 301 to the BROWSER, which resolves the relative
              # `Location: /join?…` against the dev origin and carries the short
              # link's `#seed` onto it. Left to follow the redirect itself, trunk
              # would resolve that Location against the access service, which has
              # no `/join` route, and serve its 405.
              TRUNK_CONFIG_GENERATED="./rust/tonk-ui/.Trunk.dev.toml"
              cp ./rust/tonk-ui/Trunk.toml "$TRUNK_CONFIG_GENERATED"
              # Enable scoped agent invitations in local development. Select
              # features per binary: the guest pipeline has no such feature.
              TRUNK_HTML_GENERATED="$PWD/rust/tonk-ui/.index.dev.html"
              sed -e 's/data-bin="ui"/data-bin="ui" data-cargo-features="connection-invites"/' \
                  -e 's/data-bin="worker"/data-bin="worker" data-cargo-features="connection-invites"/' \
                  ./rust/tonk-ui/index.html > "$TRUNK_HTML_GENERATED"
              if [ -n "$SHORTCUT_ORIGIN" ]; then
                # printf, not a heredoc: a heredoc's body has to sit at column
                # zero, which nixfmt then reflows the whole surrounding Nix
                # string around. Beyond `/@`: `/.well-known/tonk` is where the
                # browser reads its service endpoints (trunk otherwise serves
                # index.html for it, and the JSON parse fails as "deployment
                # configuration is invalid"), `/.well-known/did.json` is the
                # service's own DID document — unproxied it answered
                # index.html too, so anything resolving the service identity
                # got HTML where it expected JSON — and `/customer/` is the
                # registration state the worker and account panel read.
                {
                  printf '\n[[proxies]]\nbackend = "%s/@"\nno_redirect = true\n' \
                    "$SHORTCUT_ORIGIN"
                  printf '\n[[proxies]]\nbackend = "%s/.well-known/tonk"\n' \
                    "$SHORTCUT_ORIGIN"
                  printf '\n[[proxies]]\nbackend = "%s/.well-known/did.json"\n' \
                    "$SHORTCUT_ORIGIN"
                  printf '\n[[proxies]]\nbackend = "%s/customer/"\n' \
                    "$SHORTCUT_ORIGIN"
                } >>"$TRUNK_CONFIG_GENERATED"
              else
                echo "dev:web: no local access service, so /@ is unproxied; invite links stay long"
              fi
              # Caddy holds the page's port and trunk serves behind it. A
              # space's socket is an upgrade of `GET /ucan/` asking for
              # dialog's subprotocol, and trunk's WebSocket proxy neither
              # shares a path with its HTTP one nor negotiates a
              # subprotocol, so a browser would drop the handshake. Caddy
              # passes the upgrade through untouched to wherever /ucan/
              # goes, and everything else to trunk, whose own proxies are
              # unchanged.
              PAGE_PORT="''${TRUNK_SERVE_PORT:-8080}"
              TRUNK_PORT="''${DEV_WEB_TRUNK_PORT:-$((PAGE_PORT + 1))}"
              SOCKET_ORIGIN="$(printf '%s' "$ENDPOINT" | sed -E 's|^(https?://[^/]+).*|\1|')"
              SOCKET_PATH="''${ENDPOINT#"$SOCKET_ORIGIN"}"
              CADDY_CONFIG_GENERATED="$(mktemp)"
              printf '%s\n' \
                '{' \
                '  admin off' \
                '  auto_https off' \
                '  persist_config off' \
                '}' \
                ":$PAGE_PORT {" \
                '  @socket {' \
                '    path /ucan/' \
                '    header Upgrade websocket' \
                '  }' \
                '  handle @socket {' \
                "    rewrite * ''${SOCKET_PATH:-/}" \
                "    reverse_proxy $SOCKET_ORIGIN {" \
                '      header_up Host {upstream_hostport}' \
                '    }' \
                '  }' \
                '  handle {' \
                "    reverse_proxy 127.0.0.1:$TRUNK_PORT" \
                '  }' \
                '}' >"$CADDY_CONFIG_GENERATED"
              ${pkgs.caddy}/bin/caddy run --adapter caddyfile --config "$CADDY_CONFIG_GENERATED" &
              CADDY_PID=$!
              echo "dev:web: serving on http://localhost:$PAGE_PORT (trunk behind it on $TRUNK_PORT; /ucan/ sockets to $SOCKET_ORIGIN)"

              trap 'kill "$GUIDE_PID" "$ACCESS_PID" "$CADDY_PID" 2>/dev/null; pkill -f "mdbook serve ./guide" 2>/dev/null; rm -f "$TRUNK_CONFIG_GENERATED" "$TRUNK_HTML_GENERATED" "$CADDY_CONFIG_GENERATED"' EXIT INT TERM

              trunk serve "$TRUNK_HTML_GENERATED" --html-output index.html --config "$TRUNK_CONFIG_GENERATED" --proxy-backend "$ENDPOINT" --address 127.0.0.1 --port "$TRUNK_PORT"
            '';
          };
          "lint" = {
            description = "Lint the full source tree";
            command = "nix flake check";
          };
          "test:all" = {
            description = "Run the full test suite (all configurations, grab a coffee)";
            command = ''
              test:native:debug
              test:native:release
              test:web:debug
              test:web:release
              test:sw
            '';
          };

          "test:sw" = {
            description = "Service-worker lifecycle tests (update, rollback, caching)";
            # Runs against the SHIPPED `assets/service_worker.js` with
            # stubbed service-worker globals, so it pins the artifact
            # that actually deploys. No browser and no wasm needed —
            # these cover the update/rollback paths whose failure mode
            # is a user stranded on a stale build.
            # An explicit glob, not the directory: node's directory
            # discovery skips `.mjs`, so `--test <dir>` silently runs
            # nothing and still exits non-zero.
            command = "${pkgs.nodejs}/bin/node --test 'rust/tonk-ui/tests/*.test.mjs'";
          };

          "test:e2e" = {
            description = "Run serialized real-browser account integration tests";
            command = ''
              # CI supplies exact producer outputs, including on forks without
              # cache write credentials. Local runs build their inputs here.
              if [ -z "''${TONK_E2E_ARCHIVE:-}" ]; then
                nix build .#tonk-cli .#tests-e2e .#tonk-ui-preview
                TONK_BIN="$(nix eval .#tonk-cli.outPath --raw)/bin/tonk"
                TONK_UI_TEST_ARTIFACT="$(nix eval .#tonk-ui-preview.outPath --raw)"
                TONK_E2E_ARCHIVE="$(nix eval .#tests-e2e.outPath --raw)/tests-e2e.tar.zst"
              fi
              export TONK_BIN TONK_UI_TEST_ARTIFACT
              export TONK_UI_TEST_SERVER="${
                self.packages.${system}.tonk-ui-test-server-runtime
              }/bin/tonk-ui-test-server"
              test -x "$TONK_BIN"
              test -f "$TONK_UI_TEST_ARTIFACT/index.html"
              test -f "$TONK_E2E_ARCHIVE"
              export DO_NOT_TRACK=1

              # The `e2e` profile (.config/nextest.toml) serializes the
              # suite and holds the quarantine list of known-broken tests.
              cargo nextest run \
                --profile e2e \
                --workspace-remap ./ \
                --archive-file "$TONK_E2E_ARCHIVE" \
                "$@"
            '';
          };

          "test:release-e2e" = {
            description = "Test the explicitly selected release CLI and web artifacts";
            command = ''
              set -euo pipefail
              : "''${TONK_BIN:?Select the candidate CLI binary}"
              : "''${TONK_UI_TEST_ARTIFACT:?Select the candidate web artifact}"
              : "''${TONK_RELEASE_CLI_SHA256:?Supply the candidate CLI digest}"
              : "''${TONK_RELEASE_WEB_SHA256:?Supply the candidate web digest}"
              : "''${TONK_RELEASE_TEST_ARCHIVE:?Select the candidate test archive}"
              : "''${TONK_RELEASE_CONTROLLER:?Select the trusted controller checkout}"
              : "''${TONK_RELEASE_INVENTORY:?Select the inventory output file}"
              : "''${TONK_RELEASE_PARTITION:?Select the release shard}"
              ${pkgs.python3}/bin/python3 "$TONK_RELEASE_CONTROLLER/scripts/release_artifacts.py" \
                "$TONK_BIN" --expected "$TONK_RELEASE_CLI_SHA256"
              ${pkgs.python3}/bin/python3 "$TONK_RELEASE_CONTROLLER/scripts/release_artifacts.py" \
                "$TONK_UI_TEST_ARTIFACT" --tree --expected "$TONK_RELEASE_WEB_SHA256"
              export DO_NOT_TRACK=1
              cargo nextest list --profile release-gate \
                --config-file "$TONK_RELEASE_CONTROLLER/.config/nextest.toml" \
                --workspace-remap ./ --archive-file "$TONK_RELEASE_TEST_ARCHIVE" \
                --partition "$TONK_RELEASE_PARTITION" --message-format json > "$TONK_RELEASE_INVENTORY"
              cargo nextest run --profile release-gate --retries 0 \
                --config-file "$TONK_RELEASE_CONTROLLER/.config/nextest.toml" \
                --workspace-remap ./ --archive-file "$TONK_RELEASE_TEST_ARCHIVE" \
                --partition "$TONK_RELEASE_PARTITION"
            '';
          };

          "test:storybook" = {
            description = "Validate the visual product Storybook and its local links";
            command = ''
              ${pkgs.python3}/bin/python3 docs/storybook/scripts/build.py --check
              ${pkgs.python3}/bin/python3 docs/storybook/scripts/check-links.py docs/storybook
            '';
          };

          "test:storage" = {
            description = "Run the focused real-browser storage regression";
            command = "bash scripts/test-e2e-storage.sh";
          };

          "test:native:debug" = menuTestCommand {
            description = "Unit and integration tests (${system}, debug)";
            package = "tests-native-debug";
          };

          "test:native:ci" = menuTestCommand {
            description = "PR unit and integration tests (native)";
            package = "tests-native-ci";
          };

          "test:web:ci" = menuTestCommand {
            description = "PR unit tests (Wasm, pooled runner)";
            package = "tests-web-ci";
            runner = "${wbg-pool}/bin/wbg-pool";
          };

          "test:native:release" = menuTestCommand {
            description = "Unit and integration tests (${system}, release)";
            package = "tests-native-release";
          };

          "test:web:debug" = menuTestCommand {
            description = "Unit tests (wasm32-unknown-unknown, debug, pooled runner)";
            package = "tests-web-debug";
            runner = "${wbg-pool}/bin/wbg-pool";
          };

          "test:web:debug:stock" = menuTestCommand {
            description = "Unit tests (wasm32-unknown-unknown, debug, stock runner)";
            package = "tests-web-debug";
            runner = "${wasm-bindgen-cli}/bin/wasm-bindgen-test-runner";
            clearPoolEnv = true;
          };

          "test:web:release" = menuTestCommand {
            description = "Unit tests (wasm32-unknown-unknown, release, pooled runner)";
            package = "tests-web-release";
            runner = "${wbg-pool}/bin/wbg-pool";
          };

          "test:web:release:stock" = menuTestCommand {
            description = "Unit tests (wasm32-unknown-unknown, release, stock runner)";
            package = "tests-web-release";
            runner = "${wasm-bindgen-cli}/bin/wasm-bindgen-test-runner";
            clearPoolEnv = true;
          };

          "menu" = {
            description = "Display all Tonk Shell commands";
            command = "showTonkMenu";
          };
        }
        // pkgs.lib.optionalAttrs pkgs.stdenv.isDarwin {
          "build:desktop" = {
            description = "Build Tonk Desktop with host Xcode";
            command = "exec bash desktop/scripts/build-app.sh \"$@\"";
          };
          "dev:desktop" = {
            description = "Build and open Tonk Desktop";
            command = "exec bash desktop/scripts/dev.sh dev:run \"$@\"";
          };
          "dev:desktop:open" = {
            description = "Open the built Tonk Desktop";
            command = "exec bash desktop/scripts/dev.sh dev:open \"$@\"";
          };
          "test:desktop" = {
            description = "Test Tonk Desktop with host Xcode";
            command = "exec bash desktop/scripts/dev.sh test:unit \"$@\"";
          };
          "test:desktop:workflow" = {
            description = "Test Desktop against an isolated local runtime";
            command = "exec bash desktop/scripts/dev.sh test:workflow \"$@\"";
          };
        }
        // nativeGroupCommands;

        menu = makeMenu commands;

      in
      {

        checks =
          cargoChecks
          // (with pkgs; {
            nixfmt-check = runCommand "nixfmt-check" { } ''
              cd ${self}
              echo "Checking Nix file formatting..."
              ${nixfmt}/bin/nixfmt --check $(find . -name '*.nix' -type f)
              touch $out
            '';

            nix-source-refs = runCommand "nix-source-refs" { nativeBuildInputs = [ ripgrep ]; } ''
              cd ${self}
              bash scripts/check-nix-source-refs.sh .
              touch $out
            '';

          });

        devShells = with pkgs; {
          default = mkShell {
            buildInputs = devShellBuildInputs;
            nativeBuildInputs = menu.commands;
            env = devShellEnvVars;
            shellHook = makeDevShellHook menu;
          };

          ci = mkShell {
            buildInputs = devShellBuildInputs;
            nativeBuildInputs = menu.commands;
            env = devShellEnvVars;
          };
        };

        packages = rec {
          inherit wbg-pool;

          # Several crates define a `helpers` feature, and a bare
          # `--features helpers` would switch on all of them — including
          # tonk-ui's, which pulls a WebDriver client. `integration-tests`
          # names the ones that stand up a live service, which the
          # access service's HTTP-level tests are `#![cfg]`'d on.
          tests-native-debug = buildTestArchive {
            name = "native-debug";
            args = "--workspace --exclude tonk-ui --exclude tonk-core --exclude tonk-agent-peer --features integration-tests";
          };

          # Built with `release-test`: release optimizations without LTO,
          # which made this archive outrun CI's time limit.
          tests-native-release = buildTestArchive {
            name = "native-release";
            profile = "release-test";
            args = "--workspace --exclude tonk-ui --exclude tonk-core --exclude tonk-agent-peer --features integration-tests";
          };

          tests-web-debug = buildTestArchive {
            name = "web-debug";
            target = "wasm32-unknown-unknown";
            args = "--workspace --exclude tonk-cli --exclude tonk-agent-peer --exclude tonk-perf";
          };

          tests-web-release = buildTestArchive {
            name = "web-release";
            profile = "release-test";
            target = "wasm32-unknown-unknown";
            args = "--workspace --exclude tonk-cli --exclude tonk-agent-peer --exclude tonk-perf";
          };

          # The real-browser suite `test:e2e` runs. Its `integration-tests`
          # feature pulls the WebDriver stack the shared workspace artifacts
          # never compile, hence its own dependency-only build.
          tests-e2e = buildTestArchive {
            name = "e2e";
            args = "--package tonk-ui --features integration-tests,connection-invites";
          };

          tests-native-ci = buildTestArchive {
            name = "native-ci";
            profile = "ci-test";
            args = "--workspace --exclude tonk-ui --exclude tonk-core --exclude tonk-agent-peer --features integration-tests";
          };

          # The reduced ci-test profile traps in Wasm repository tests. Keep
          # the established test profile here while retaining matched caches.
          tests-web-ci = buildTestArchive {
            name = "web-ci";
            profile = "test";
            target = "wasm32-unknown-unknown";
            args = "--workspace --exclude tonk-cli --exclude tonk-agent-peer --exclude tonk-perf";
          };

          tests-e2e-ci = buildTestArchive {
            name = "e2e-ci";
            profile = "ci-test";
            args = "--package tonk-ui --features integration-tests,connection-invites";
          };

          tests = pkgs.runCommand "tests-all" { } ''
            mkdir -p $out
            cp ${self.packages.${system}.tests-native-debug}/*.tar.zst $out/
            cp ${self.packages.${system}.tests-native-release}/*.tar.zst $out/
            cp ${self.packages.${system}.tests-web-debug}/*.tar.zst $out/
            cp ${self.packages.${system}.tests-web-release}/*.tar.zst $out/
          '';

          # Static on x86_64 Linux: the release binary has to start on any
          # distribution, not only where Nix's glibc is installed.
          tonk-cli = (if system == "x86_64-linux" then buildStaticCrate else buildCrate) {
            pname = "tonk-cli";
            cargoExtraArgs = "--package tonk-cli";
            TONK_POSTHOG_KEY = posthogKey;
            TONK_COMMIT_TIME = commitTime;
            fixupPhase = darwinBinaryFixup;
          };

          # The local peer agent hosts launch as a stdio MCP server. Native
          # only; released beside the CLI with the same signing.
          tonk-agent-peer = (if system == "x86_64-linux" then buildStaticCrate else buildCrate) {
            pname = "tonk-agent-peer";
            cargoExtraArgs = "--package tonk-agent-peer";
            TONK_COMMIT_TIME = commitTime;
            fixupPhase = darwinBinaryFixup;
          };

          # What `nix build` makes is a trial of tonk: it converts nothing an
          # earlier release wrote. These are the same packages said to be a
          # release (`BUILD` in rust/dialog-reactor/src/trial.rs). Only the
          # workflows that publish one name them; scripts/release_builds.py
          # reads the workflows and refuses any other.
          tonk-cli-release = asRelease tonk-cli;
          tonk-agent-peer-release = asRelease tonk-agent-peer;
          tonk-ui-release = asRelease tonk-ui;

          # The native half of the bench/trace stack the stability scenarios
          # run on: the local access service and the logging front proxy.
          tonk-bench-stack = buildCrate {
            pname = "tonk-bench-stack";
            cargoExtraArgs = "--package tonk-access-service --features tonk-access-service/helpers --bin tonk-access-local --package tonk-perf --bin tonk-perf";
            doCheck = false;
          };

          tonk-cli-ci = (if system == "x86_64-linux" then buildStaticCrate else buildCrate) {
            pname = "tonk-cli-ci";
            CARGO_PROFILE = "ci-release";
            cargoExtraArgs = "--package tonk-cli";
            TONK_POSTHOG_KEY = posthogKey;
            TONK_COMMIT_TIME = commitTime;
            fixupPhase = darwinBinaryFixup;
          };

          tonk-ui =
            (buildTrunkCrate {
              pname = "tonk-ui";
              trunkConfig = "./rust/tonk-ui/Trunk.toml";
              # The builds Trunk runs for the three `rel="rust"` links in
              # rust/tonk-ui/index.html, with the features `preBuild` adds.
              # Keep profiles, binaries and features in step with those links.
              depsBuildCommand = ''
                cargo build --profile wasm-ui-release \
                  --manifest-path rust/tonk-ui/Cargo.toml --bin ui --features connection-invites
                cargo build --profile wasm-worker-release \
                  --manifest-path rust/tonk-ui/Cargo.toml --bin worker --features connection-invites
                cargo build --profile wasm-release \
                  --manifest-path rust/tonk-guest/Cargo.toml --bin guest
              '';
              TONK_POSTHOG_KEY = posthogKey;
              TONK_COMMIT_TIME = commitTime;
              postFixup = splitWorker + ''
                ${./rust/tonk-ui/scripts/stamp-service-worker.sh} "$out"
              '';
            }).overrideAttrs
              (old: {
                # Enable invitations in every deployment, including production.
                # Select features per binary; the guest crate has no such feature.
                preBuild = old.preBuild + ''
                  sed -i \
                    -e 's/data-bin="ui"/data-bin="ui" data-cargo-features="connection-invites"/' \
                    -e 's/data-bin="worker"/data-bin="worker" data-cargo-features="connection-invites"/' \
                    index.html
                '';
              });

          # Previews and staging once enabled invitations that production
          # lacked. `tonk-ui` now enables them everywhere, so these name the
          # same derivation. A renamed copy would hash differently and make
          # every deployment's Wrangler build compile the browser bundle again.
          tonk-ui-preview = tonk-ui;

          # Reduced browser optimization caused worker Wasm traps in account
          # flows. Share the established browser output between PR deployment
          # and E2E; the producer still builds it only once for all shards.
          tonk-ui-ci = tonk-ui;

          tonk-access-service = buildWasmCrate {
            pname = "tonk-access-service";

            buildPhase = ''
              cd rust/tonk-access-service
              worker-build --release
              echo "fin"
            '';

            installPhase = ''
              mkdir -p $out
              cp -r ./build/* $out/
            '';
          };

          tonk-cloudflare-artifacts = cloudflareArtifacts tonk-ui;

          # What tonk.network, tonk.spot and tonk.foundation serve.
          tonk-cloudflare-release-artifacts = cloudflareArtifacts tonk-ui-release;

          # Same output as `tonk-cloudflare-artifacts`, for the same reason as
          # `tonk-ui-preview`: Wrangler's preview build
          # command then finds the bundle the workflow already built.
          tonk-cloudflare-preview-artifacts = tonk-cloudflare-artifacts;
          tonk-cloudflare-ci-artifacts = tonk-cloudflare-artifacts;

          # This package is used by integration tests to run a web server
          # over a local deployment of tonk-ui with Caddy as reverse proxy
          # to route /ucan/* to the access service
          tonk-ui-test-server = pkgs.writeShellScriptBin "tonk-ui-test-server" ''
            export TONK_UI_TEST_ARTIFACT="''${TONK_UI_TEST_ARTIFACT:-${tonk-ui}}"
            exec ${tonk-ui-test-server-runtime}/bin/tonk-ui-test-server "$@"
          '';

          # Runtime-only launcher for CI: selecting an artifact must not pull
          # the default optimized browser artifact into the CI shell closure.
          tonk-ui-test-server-runtime =
            with pkgs;
            writeScriptBin "tonk-ui-test-server" ''
              #!${bash}/bin/bash
              set -euo pipefail
              PORT=''${1:-8080}
              ACCESS_SERVICE_PORT=''${2:-8090}
              DEPLOYMENT_FIXTURE_ROOT=''${3:-}
              # A second deployment, for tests that sign a browser in through
              # another one: the same app at https://127.0.0.1:$SIBLING_PORT,
              # in front of its own access service.
              SIBLING_PORT=''${4:-}
              SIBLING_ACCESS_SERVICE_PORT=''${5:-}
              ARTIFACT_ROOT=''${TONK_UI_TEST_ARTIFACT:-}
              if [ -z "$ARTIFACT_ROOT" ]; then
                  echo "Set TONK_UI_TEST_ARTIFACT to a built Tonk UI output (or run test:e2e)." >&2
                  exit 1
              fi
              if [ ! -f "$ARTIFACT_ROOT/index.html" ] || [ ! -f "$ARTIFACT_ROOT/service_worker.js" ]; then
                  echo "Invalid Tonk test artifact: $ARTIFACT_ROOT" >&2
                  exit 1
              fi

              if [ -n "$DEPLOYMENT_FIXTURE_ROOT" ]; then
                  GENERATION_A="$DEPLOYMENT_FIXTURE_ROOT/generation-a"
                  mkdir -p "$GENERATION_A"
                  cp -r "$ARTIFACT_ROOT"/. "$GENERATION_A/"
                  # Integration tests publish a separately stamped generation
                  # and atomically repoint this symlink. The browser profile,
                  # registration, caches, and IndexedDB all survive the swap.
                  chmod -R u+w "$GENERATION_A"
                  ln -s generation-a "$DEPLOYMENT_FIXTURE_ROOT/current"
                  TONK_UI_ROOT="$DEPLOYMENT_FIXTURE_ROOT/current"
              else
                  TONK_UI_ROOT="$ARTIFACT_ROOT"
              fi

              # Name the build under test. The artifact is pinned into this
              # script at runtime; the harness records this line so a log always says
              # which build produced it.
              BUILD_ID=unknown
              while IFS= read -r line; do
                  case "$line" in
                      'const BUILD_ID = "'*)
                          BUILD_ID=''${line#const BUILD_ID = \"}
                          BUILD_ID=''${BUILD_ID%\";}
                          break
                          ;;
                  esac
              done < "$ARTIFACT_ROOT/service_worker.js"
              SIBLING_SITE=""
              if [ -n "$SIBLING_PORT" ]; then
                  SIBLING_SITE="https://127.0.0.1:$SIBLING_PORT {
                  tls internal
                  handle /.well-known/tonk {
                      reverse_proxy localhost:$SIBLING_ACCESS_SERVICE_PORT
                  }
                  handle /.well-known/did.json {
                      reverse_proxy localhost:$SIBLING_ACCESS_SERVICE_PORT
                  }
                  handle /ucan/* {
                      reverse_proxy localhost:$SIBLING_ACCESS_SERVICE_PORT
                  }
                  handle /customer/* {
                      reverse_proxy localhost:$SIBLING_ACCESS_SERVICE_PORT
                  }
                  handle {
                      root * \"$TONK_UI_ROOT\"
                      try_files {path} {path}/index.html /index.html
                      file_server
                  }
              }"
              fi

              echo "Test server artifact $ARTIFACT_ROOT build $BUILD_ID"
              echo "Test server live at https://tonk.network:$PORT and https://localhost:$PORT"
              # `nix run` execs this script, and this exec in turn makes Caddy
              # the process owned by the test helper. Killing its `Child` then
              # cannot orphan a grandchild. Stdin avoids leaking a temp config.
              exec ${caddy}/bin/caddy run --config - --adapter caddyfile << EOF
              {
                  skip_install_trust
                  auto_https disable_redirects
                  servers {
                      protocols h1 h2
                  }
              }
              https://tonk.network:$PORT, https://localhost:$PORT {
                  tls internal
                  handle /.well-known/tonk {
                      reverse_proxy localhost:$ACCESS_SERVICE_PORT
                  }
                  # The access service's DID document, which says where it
                  # is reached: a client dials its socket only because the
                  # document names it, as against a deployed service.
                  handle /.well-known/did.json {
                      reverse_proxy localhost:$ACCESS_SERVICE_PORT
                  }
                  handle /ucan/* {
                      reverse_proxy localhost:$ACCESS_SERVICE_PORT
                  }
                  handle /customer/* {
                      reverse_proxy localhost:$ACCESS_SERVICE_PORT
                  }
                  handle {
                      @historical header Cookie *tonk-test-generation=a*
                      root * "$TONK_UI_ROOT"
                      root @historical "$DEPLOYMENT_FIXTURE_ROOT/generation-a"
                      # Resolve static directory pages before the SPA fallback.
                      # /agent/ must serve the bytes stamped in the manifest.
                      try_files {path} {path}/index.html /index.html
                      file_server
                  }
              }
              $SIBLING_SITE
              EOF
            '';
        }
        // nativeGroupPackages;
      }
    );

  # Building 3P wrangler is slow; this configures pulling from a cache
  # SEE: https://github.com/emrldnix/wrangler?tab=readme-ov-file#using-the-nar-cache
  nixConfig = {
    extra-substituters = [
      "https://tonk-test-cache.cachix.org"
      "https://wrangler.cachix.org"
    ];
    extra-trusted-public-keys = [
      "tonk-test-cache.cachix.org-1:H6CaKCO7CeGEq3NTQsHDPuC0+aaxwI1sDXZWloIWqEo="
      "wrangler.cachix.org-1:N/FIcG2qBQcolSpklb2IMDbsfjZKWg+ctxx0mSMXdSs="
    ];
  };
}
