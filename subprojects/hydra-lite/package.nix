# `hydra-lite`, wrapped so it runs standalone outside NixOS. `nix`,
# `nix-eval-jobs`, and the `hydra-queue-runner` it spawns are all found the
# same way every other Hydra program finds its own programs: through
# `hydraPrograms` (`packaging/programs.nix`), not `PATH`. `postgresql` (for
# `test-utils`'s ephemeral Postgres) and `hydra-builder` (so an operator can
# join the batch from the same shell) are the only things still on `PATH`.
{
  lib,
  stdenv,
  makeWrapper,

  version,
  rustWorkspace,
  hydraPrograms,
  nixComponents,
  postgresql_17,
  coreutils,
}:

let
  envArgs = hydraPrograms.toSetArgs (
    hydraPrograms.envFor { localPath = name: "${rustWorkspace.${name}}/bin/${name}"; }
      hydraPrograms.programs.hydra-lite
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
