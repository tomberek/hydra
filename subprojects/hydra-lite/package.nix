# `hydra-lite`, wrapped with everything it and the `hydra-queue-runner`
# child process it spawns need on `PATH`, so it runs standalone outside
# NixOS: `postgresql` for `test-utils`'s ephemeral Postgres, `nix`/
# `nix-eval-jobs`/`hydra-builder` for its own defaults and printed hints.
# `HYDRA_PROGRAM_NIX` comes from `hydraPrograms`, same as
# `hydra-queue-runner`'s own wiring, so both agree on where `nix` is.
{
  lib,
  stdenv,
  makeWrapper,

  version,
  rustWorkspace,
  hydraPrograms,
  nixComponents,
  nix-eval-jobs,
  postgresql_17,
  coreutils,
}:

let
  envArgs = lib.concatLists (
    lib.mapAttrsToList (name: value: [
      "--set"
      name
      value
    ]) (hydraPrograms.envFor { } hydraPrograms.programs.hydra-lite)
  );
in
stdenv.mkDerivation {
  pname = "hydra-lite";
  inherit version;

  dontUnpack = true;
  dontBuild = true;
  strictDeps = true;

  nativeBuildInputs = [ makeWrapper ];

  installPhase =
    ''
      runHook preInstall
      mkdir -p "$out/bin"
    ''
    + lib.escapeShellArgs (
      [
        "makeWrapper"
        "${rustWorkspace.hydra-lite}/bin/hydra-lite"
        "${placeholder "out"}/bin/hydra-lite"
        "--prefix"
        "PATH"
        ":"
        (lib.makeBinPath [
          postgresql_17
          nixComponents.nix-cli
          nix-eval-jobs
          rustWorkspace.hydra-queue-runner
          rustWorkspace.hydra-builder
          # TestPg execs `id -un`, and initdb itself needs a few coreutils.
          coreutils
        ])
      ]
      ++ envArgs
    )
    + "\n"
    + ''
      runHook postInstall
    '';

  meta = {
    description = "Ephemeral, CI-managed Hydra: a local queue runner and database for one batch of builds (Rust)";
    mainProgram = "hydra-lite";
  };
}
