{
  description = "Crux C/C++ source package manager development environment";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
    in
    {
      packages.${system}.default = pkgs.rustPlatform.buildRustPackage {
        pname = "crux";
        version = "0.2.4";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;

        nativeBuildInputs = with pkgs; [
          cmake
          pkg-config
        ];

        doCheck = false;
      };

      devShells.${system}.default = pkgs.mkShell {
        # Keep sanitizer linker probes stable inside this shell. A non-empty
        # NIX_CFLAGS_LINK changed the linker invocation enough to break them;
        # do not remove this without reproducing that behavior first.
        NIX_CFLAGS_LINK = "";
        packages = pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.bubblewrap ++ (with pkgs; [
          rustc
          cargo
          rustfmt
          clippy
          git
          gcc
          cmake
          meson
          ninja
          pkg-config
          nodejs_24
          pnpm
        ]);
      };
    };
}
