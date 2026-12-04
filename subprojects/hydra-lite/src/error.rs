#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    MissingProgram(#[from] hydra_programs::Missing),

    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("serializing queue-runner config: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("the hydra-queue-runner process exited before becoming ready")]
    QueueRunnerExited,

    #[error("timed out waiting for hydra-queue-runner to become ready")]
    ReadyTimeout,

    #[error("timed out waiting for submitted builds to finish")]
    DrainTimeout,

    #[error(
        "no .drv paths were given to submit (pass them as arguments, via --drv-file, or via --eval)"
    )]
    NoDrvsGiven,

    #[error("nix-eval-jobs produced no stdout pipe")]
    NixEvalJobsNoStdout,

    #[error("nix-eval-jobs exited with {0}")]
    NixEvalJobsFailed(std::process::ExitStatus),

    #[error("could not determine the current user name (`id -un` gave non-UTF-8 output)")]
    Logname,

    #[error("interrupted")]
    Interrupted,
}
