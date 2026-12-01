//! Evaluates a flake with `nix-eval-jobs` and submits each job's `.drv` as
//! soon as it's reported, rather than waiting for the whole evaluation.
//! Mirrors `hydra-evaluator`'s invocation, trimmed to what a one-shot
//! submission needs: no jobset inputs, no `meta`, no constituents.

use std::process::Stdio;

use tokio::io::{AsyncBufReadExt as _, BufReader};

use crate::error::Error;
use crate::submit;

/// One job, as `nix-eval-jobs` reports it. Deliberately loose, like
/// `hydra-evaluator`'s own `Job`: an unknown field is not our business to
/// reject.
#[derive(Debug, serde::Deserialize)]
struct Job {
    #[serde(default)]
    attr: String,
    error: Option<String>,
    #[serde(rename = "drvPath")]
    drv_path: Option<String>,
}

fn select_expr() -> &'static str {
    "flake: flake.outputs.hydraJobs or flake.outputs.checks or (throw \"flake does not provide any Hydra jobs or checks\")"
}

/// Returns the number of jobs successfully submitted.
pub(crate) async fn stream_submit(
    nix_eval_jobs_bin: &std::path::Path,
    flake: &str,
    gc_roots_dir: &std::path::Path,
    client: &reqwest::Client,
    rest_addr: std::net::SocketAddr,
    jobset_id: i32,
) -> Result<usize, Error> {
    let mut child = tokio::process::Command::new(nix_eval_jobs_bin)
        .args([
            "--option",
            "eval-cache",
            "false",
            "--flake",
            flake,
            "--select",
            select_expr(),
        ])
        .arg("--gc-roots-dir")
        .arg(gc_roots_dir)
        .env_remove("NIX_PATH")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let stdout = child.stdout.take().ok_or(Error::NixEvalJobsNoStdout)?;
    let mut lines = BufReader::new(stdout).lines();

    let mut submitted = 0usize;
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let job: Job = match serde_json::from_str(&line) {
            Ok(job) => job,
            Err(e) => {
                tracing::warn!("nix-eval-jobs sent unreadable JSON: {e}: {line}");
                continue;
            }
        };
        if let Some(error) = job.error {
            tracing::warn!(attr = %job.attr, %error, "job failed to evaluate, skipping");
            continue;
        }
        let Some(drv_path) = job.drv_path else {
            continue;
        };
        let Some(basename) = submit::basename(&drv_path) else {
            tracing::warn!(attr = %job.attr, %drv_path, "job has no usable drv path, skipping");
            continue;
        };
        submit::submit_one(client, rest_addr, jobset_id, basename).await?;
        tracing::info!(attr = %job.attr, drv = %basename, "submitted job discovered by nix-eval-jobs");
        submitted += 1;
    }

    let status = child.wait().await?;
    if !status.success() {
        return Err(Error::NixEvalJobsFailed(status));
    }

    Ok(submitted)
}
