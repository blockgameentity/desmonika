{ lib, rustPlatform, pkg-config, sqlite }:
rustPlatform.buildRustPackage {
  pname = "desmonika";
  version = "0.1.0";
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./src ];
  };
  cargoLock.lockFile = ./Cargo.lock;
  # nixpkgs' cargo setup hook sets LIBSQLITE3_SYS_USE_PKG_CONFIG=1, which makes rusqlite
  # link the system SQLite even with its `bundled` feature.
  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ sqlite ];
  meta.mainProgram = "desmonika";
}
