{
  description = "Aurora - unofficial Rust + egui desktop client for Navidrome/Subsonic";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});

      # Libraries that winit/wgpu/x11rb dlopen() at runtime, so they never show
      # up in the binary's NEEDED entries.
      runtimeLibs =
        pkgs: with pkgs; [
          vulkan-loader
          wayland
          libxkbcommon
          libx11
          libxcb
          libxcursor
          libxi
          libxrandr
        ];
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          inherit (pkgs) lib;
          cargoToml = lib.importTOML ./Cargo.toml;
        in
        rec {
          aurora = pkgs.rustPlatform.buildRustPackage {
            pname = "aurora";
            inherit (cargoToml.package) version;

            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./build.rs
                ./src
                ./assets
              ];
            };

            # Every dependency comes from crates.io and is checked against the
            # checksums in Cargo.lock.
            cargoLock.lockFile = ./Cargo.lock;

            # egui-wgpu queues a frame's uploads before acquiring the surface and
            # returns without submitting them if that fails, so staging memory
            # grows without bound. Submit them on the error path too.
            postPatch = ''
              crate=$(echo "$cargoDepsCopy"/egui-wgpu-0.32.3 "$cargoDepsCopy"/*/egui-wgpu-0.32.3 | tr ' ' '\n' | grep -v '[*]' | head -n1)
              cp -rL "$crate" egui-wgpu-patched
              chmod -R u+w egui-wgpu-patched
              rm -rf "$crate"
              mv egui-wgpu-patched "$crate"
              substituteInPlace "$crate/src/winit.rs" --replace-fail \
                'Err(err) => match (*self.configuration.on_surface_error)(err) {' \
                'Err(err) => match { render_state.queue.submit(user_cmd_bufs); (*self.configuration.on_surface_error)(err) } {'
              sed -i 's/"files":{[^}]*}/"files":{}/' "$crate/.cargo-checksum.json"
            '';

            nativeBuildInputs = with pkgs; [
              pkg-config
              makeWrapper
              copyDesktopItems
            ];

            buildInputs = [ pkgs.alsa-lib ];

            desktopItems = [
              (pkgs.makeDesktopItem {
                name = "dev.noan.Aurora"; # must match the Wayland app_id
                desktopName = "Aurora";
                comment = "Navidrome/Subsonic music player";
                exec = "aurora";
                icon = "aurora";
                categories = [
                  "AudioVideo"
                  "Audio"
                  "Player"
                ];
                startupWMClass = "dev.noan.Aurora";
              })
            ];

            postInstall = ''
              for size in 16 32 48 64 128 256; do
                install -Dm644 assets/appicon/aurora_$size.png \
                  $out/share/icons/hicolor/''${size}x''${size}/apps/aurora.png
              done
            '';

            # The self-updater only makes sense for the AppImage; Nix owns
            # updates here, so keep it switched off.
            postFixup = ''
              wrapProgram $out/bin/aurora \
                --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath (runtimeLibs pkgs)} \
                --suffix PATH : ${lib.makeBinPath [ pkgs.xdg-utils ]} \
                --set AURORA_DISABLE_UPDATER 1
            '';

            meta = {
              description = "Unofficial Rust + egui port of Aura, a Navidrome/Subsonic client";
              homepage = "https://github.com/noanGit/aurora-rs";
              license = lib.licenses.gpl3Only;
              mainProgram = "aurora";
              platforms = systems;
            };
          };
          default = aurora;
        }
      );

      apps = forAllSystems (pkgs: rec {
        aurora = {
          type = "app";
          program = nixpkgs.lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.aurora;
          meta.description = "Run Aurora";
        };
        default = aurora;
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.aurora ];
          packages = with pkgs; [
            clippy
            rustfmt
            rust-analyzer
          ];
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (runtimeLibs pkgs);
          AURORA_DISABLE_UPDATER = "1";
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt);
    };
}
