{
  description = "wupdedup - A high-performance file deduplication and multicloud storage management tool";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    # Modern Rust toolchain management
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };

    # Advanced Rust build system with incremental builds
    crane = {
      url = "github:ipetkov/crane";
    };

    # Utilities for multi-system builds
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, crane, fenix, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};

        # Use stable Rust toolchain via Fenix
        toolchain = fenix.packages.${system}.stable.toolchain;

        # Create crane library with our toolchain
        craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

        # rclone owns all cloud access (plan 002 D4): RcloneSource runs this
        # binary. It is put on the installed program's PATH, in the devShell
        # and in the test check (tests/rclone_test.rs runs it over temp dirs).
        #
        # WORKAROUND: rclone has no SmugMug backend upstream yet. Patch in
        # https://github.com/rclone/rclone/pull/9963 (0001, the PR's backend/
        # diff against its merge-base) plus our `permissions` option (0002,
        # lets a remote authorize with Read only; to be offered upstream).
        # Both apply to nixpkgs rclone 1.76.1 and add no Go dependencies, so
        # vendorHash is unchanged. Remove when a released rclone ships the
        # smugmug backend with a permissions option: drop the overrideAttrs.
        rclone = pkgs.rclone.overrideAttrs (old: {
          patches = (old.patches or [ ]) ++ [
            ./nix/rclone/0001-smugmug-backend-pr9963.patch
            ./nix/rclone/0002-smugmug-permissions-option.patch
          ];
        });

        # WORKAROUND: since Rust 1.90, x86_64-unknown-linux-gnu links with the
        # bundled rust-lld by default. That bypasses the Nix ld-wrapper, so
        # binaries get no RUNPATH to Nix store libs and fail at runtime with
        # "error while loading shared libraries: libssl.so.3" (cargo test exit
        # 127). Opt back into the system linker. The flag is only stable on
        # x86_64/loongarch64 linux-gnu. Remove once the toolchain/crane handle
        # rust-lld rpaths under Nix (TODO: re-check on each toolchain bump).
        linkerRustflags = pkgs.lib.optionalString (system == "x86_64-linux") "-C linker-features=-lld";

        # Common build arguments shared across all derivations
        commonArgs = {
          # cleanCargoSource keeps only Rust/Cargo files; the index schema
          # (src/db/schema.sql, include_str!) must reach the sandbox too.
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = path: type:
              (pkgs.lib.hasSuffix ".sql" path) || (craneLib.filterCargoSources path type);
            name = "source";
          };
          strictDeps = true;

          # Runtime dependencies and system libraries. No OpenSSL: reqwest
          # 0.13 uses rustls (aws-lc-rs) and object_store was removed.
          buildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
            # macOS-specific dependencies
            # Security/SystemConfiguration frameworks come with the default
            # Darwin SDK; darwin.apple_sdk.frameworks was removed from nixpkgs.
            pkgs.libiconv
          ];

          # reqwest 0.13 verifies TLS against the OS trust store
          # (rustls-platform-verifier); the Nix build sandbox has none, so
          # Client::builder().build() fails ("builder error") in tests.
          # Point it at nixpkgs' CA bundle for builds/checks.
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";

          # Performance optimization for parallel builds
          CARGO_BUILD_JOBS = toString (if pkgs.stdenv.hostPlatform.isDarwin then 8 else 16);

          # Enforce warning-free builds (will fail on any warnings)
          RUSTFLAGS = "-D warnings ${linkerRustflags}";
        };

        # Build just the dependencies (for faster incremental builds)
        cargoArtifacts = craneLib.buildDepsOnly (commonArgs // {
          pname = "wupdedup-deps";
        });

        # Build the main application
        wupdedup = craneLib.buildPackage (commonArgs // {
          inherit cargoArtifacts;
          pname = "wupdedup";
          version = "0.1.0";

          # Set the nix shell name for proper prompt detection
          name = "wupdedup";

          # Pinned rclone first on PATH (WUPDEDUP_RCLONE overrides it). The
          # package's checkPhase runs cargo test, so rclone is needed there too.
          nativeBuildInputs = [ pkgs.makeWrapper rclone ];
          postInstall = ''
            wrapProgram $out/bin/wupdedup --prefix PATH : ${rclone}/bin
          '';

          # Additional metadata
          meta = with pkgs.lib; {
            description = "A high-performance file deduplication and multicloud storage management tool";
            homepage = "https://github.com/timblaktu/wupdedup";
            license = licenses.mit;
            maintainers = [ "Tim Blaktu" ];
            platforms = platforms.unix;
          };
        });

        # Clippy checks (runs clippy on the codebase)
        wupdedup-clippy = craneLib.cargoClippy (commonArgs // {
          inherit cargoArtifacts;
          cargoClippyExtraArgs = "--all-targets --all-features -- --deny warnings";
        });

        # Documentation generation
        wupdedup-doc = craneLib.cargoDoc (commonArgs // {
          inherit cargoArtifacts;
        });

        # Run tests with nextest (faster parallel test runner)
        wupdedup-nextest = craneLib.cargoNextest (commonArgs // {
          inherit cargoArtifacts;
          partitions = 1;
          partitionType = "count";
          cargoNextestExtraArgs = "--all-features";
          nativeBuildInputs = [ rclone ];
        });

        # Formatting check
        wupdedup-fmt = craneLib.cargoFmt {
          inherit (commonArgs) src;
        };

      in
      {
        packages = {
          default = wupdedup;
          wupdedup = wupdedup;
        };

        # All checks that run in CI
        checks = {
          inherit
            wupdedup
            wupdedup-clippy
            wupdedup-doc
            wupdedup-nextest
            wupdedup-fmt;
        };

        # Comprehensive development shell
        devShells.default = craneLib.devShell {
          # Inherit all build inputs from the package
          inputsFrom = [ wupdedup ];

          # Set shell name for prompt detection
          name = "wupdedup";

          # Additional development tools
          packages = with pkgs; [
            # Enhanced development workflow
            cargo-watch # Auto-rebuild on file changes
            cargo-edit # cargo add/rm/upgrade commands
            cargo-expand # View macro expansions
            cargo-audit # Security vulnerability scanning
            cargo-outdated # Check for outdated dependencies
            cargo-machete # Find unused dependencies

            # Testing and benchmarking
            cargo-nextest # Faster test runner
            criterion # Already in Cargo.toml but useful as standalone tool

            # Code quality and analysis
            rust-analyzer # IDE language server
            rustfmt # Code formatting
            clippy # Linting

            # Performance profiling (relevant for file deduplication)
            valgrind # Memory debugging
            perf-tools # CPU profiling
            hyperfine # Command-line benchmarking

            # Development utilities
            just # Command runner (if using justfile)
            direnv # Automatic environment loading

            # sqlite3 CLI for inspecting the index (the app links its own bundled SQLite)
            sqlite

            # RcloneSource runs it; tests/rclone_test.rs needs it
            rclone
          ];

          # Development environment variables
          shellHook = ''
            # Set up wupdedup-specific environment
            export name="wupdedup"
            export NIX_SHELL_NAME="wupdedup"
            
            echo "🔨 Entering wupdedup development environment"
            echo "📦 Rust toolchain: $(rustc --version)"
            echo "🛠️  Available tools: cargo-watch, cargo-nextest, rust-analyzer, and more"
            echo "🎨 Prompt: Your existing zsh config will show [nix:wupdedup] indicator"
            echo ""
            echo "Quick commands:"
            echo "  cargo watch -x check    # Auto-check on file changes"
            echo "  cargo nextest run       # Fast parallel testing" 
            echo "  cargo bench             # Run benchmarks"
            echo "  nix flake check         # Run all CI checks"
            echo ""
          '';

          # Development-specific environment variables
          RUST_BACKTRACE = "1";
          RUST_LOG = "debug";

          # Provide rust source for IDE navigation
          RUST_SRC_PATH = "${toolchain}/lib/rustlib/src/rust/library";

          # Optimize for development builds
          CARGO_PROFILE_DEV_DEBUG = "1"; # Include debug symbols
          CARGO_INCREMENTAL = "1"; # Enable incremental compilation

          # Benchmarking configuration
          CRITERION_HOME = "./.criterion"; # Store benchmark results locally

          # Override RUSTFLAGS for development (allow warnings during development)
          RUSTFLAGS = "-D unused-imports -D unused-variables ${linkerRustflags}"; # Still deny some critical warnings
        };

        # Minimal shell for CI environments
        devShells.ci = craneLib.devShell {
          inputsFrom = [ wupdedup ];
          name = "wupdedup-ci";
          RUSTFLAGS = linkerRustflags;
          packages = with pkgs; [
            cargo-nextest
            cargo-audit
            rclone
          ];
        };

        # Performance testing shell with additional profiling tools
        devShells.perf = craneLib.devShell {
          inputsFrom = [ wupdedup ];
          name = "wupdedup-perf";
          RUSTFLAGS = linkerRustflags;
          packages = with pkgs; [
            cargo-nextest
            valgrind
            perf-tools
            hyperfine
            flamegraph
            cargo-flamegraph
          ];

          shellHook = ''
            export name="wupdedup-perf"
            echo "🚀 Performance testing environment loaded"
            echo "Available profiling tools: valgrind, perf, flamegraph, hyperfine"
          '';
        };
      });
}
