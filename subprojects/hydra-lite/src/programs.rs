//! Where to find the programs `hydra-lite` spawns, named like every other
//! Hydra program (see the `hydra-programs` crate): `HYDRA_PROGRAM_<NAME>`.

hydra_programs::program!(pub(crate) QueueRunnerBin, "hydra-queue-runner");
hydra_programs::program!(pub(crate) NixEvalJobsBin, "nix-eval-jobs");
