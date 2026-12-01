mod error;
mod eval;
mod progress;
mod seed;
mod submit;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Parser;
use error::Error;

#[derive(Parser, Debug)]
#[clap(author, version, about)]
struct Cli {
    /// `.drv` paths to submit (full `/nix/store/...` paths or bare basenames)
    drvs: Vec<PathBuf>,

    /// File with one `.drv` path per line, for batches too large for argv
    #[clap(long)]
    drv_file: Option<PathBuf>,

    /// A flake reference to evaluate with `nix-eval-jobs` (its
    /// `hydraJobs`/`checks` output); each job is submitted as soon as it is
    /// discovered, so builders can start before evaluation finishes
    #[clap(long)]
    eval: Option<String>,

    /// Path to the `hydra-queue-runner` binary
    #[clap(long, env = "HYDRA_LITE_QUEUE_RUNNER_BIN", default_value = "hydra-queue-runner")]
    queue_runner_bin: PathBuf,

    /// Path to the `nix-eval-jobs` binary, used when `--eval` is given
    #[clap(long, env = "HYDRA_LITE_NIX_EVAL_JOBS_BIN", default_value = "nix-eval-jobs")]
    nix_eval_jobs_bin: PathBuf,

    /// How often to poll for queue drain, in milliseconds
    #[clap(long, default_value_t = 500)]
    poll_interval_ms: u64,

    /// How long to wait for `hydra-queue-runner` to start answering on its REST port, in seconds
    #[clap(long, default_value_t = 30)]
    ready_timeout_secs: u64,

    /// How long to wait for every submitted build to finish before giving up, in seconds
    #[clap(long, default_value_t = 3600)]
    drain_timeout_secs: u64,

    /// How often to print a progress heartbeat (machine/build counts), in seconds
    #[clap(long, default_value_t = 5)]
    heartbeat_interval_secs: u64,

    /// Let `hydra-queue-runner`'s own (verbose) logs print directly to the
    /// terminal, instead of redirecting them to a log file in the work dir
    #[clap(long)]
    verbose: bool,

    /// Don't stream each building step's build log live; only print
    /// start/finish lines
    #[clap(long)]
    no_log_stream: bool,

    /// Port for the gRPC server that builders connect to. Defaults to an
    /// ephemeral port; honors `$PORT` if set, so a platform-assigned port
    /// is used consistently instead of a random one. By itself this stays
    /// loopback-only — pass `--grpc-bind-all` too if something outside
    /// this machine needs to reach it.
    #[clap(long, env = "PORT")]
    grpc_port: Option<u16>,

    /// Bind the gRPC server on all interfaces instead of only loopback, so
    /// a builder on another machine can actually connect. hydra-lite does
    /// not configure any authentication for the queue runner it starts
    /// (no token file, no mTLS), so only pass this on a network you trust
    /// — anyone who can reach the port can join as a builder and report
    /// arbitrary build results.
    #[clap(long)]
    grpc_bind_all: bool,
}

fn free_tcp_addr(host: std::net::IpAddr) -> Result<SocketAddr, Error> {
    let listener = std::net::TcpListener::bind((host, 0))?;
    Ok(listener.local_addr()?)
}

fn grpc_bind_addr(cli: &Cli) -> Result<SocketAddr, Error> {
    let host = if cli.grpc_bind_all {
        std::net::Ipv4Addr::UNSPECIFIED
    } else {
        std::net::Ipv4Addr::LOCALHOST
    };
    match cli.grpc_port {
        Some(port) => Ok(SocketAddr::from((host, port))),
        None => free_tcp_addr(host.into()),
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QueueRunnerToml {
    db_url: String,
    hydra_data_dir: String,
    roots_dir: String,
}

/// Removed on drop, even if dropped early by a cancelled `tokio::select!` branch.
#[derive(Debug)]
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(path: PathBuf) -> Result<Self, Error> {
        fs_err::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl std::ops::Deref for WorkDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs_err::remove_dir_all(&self.0);
    }
}

async fn wait_ready(
    client: &reqwest::Client,
    rest_addr: SocketAddr,
    child: &mut tokio::process::Child,
    timeout: Duration,
) -> Result<(), Error> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(resp) = client
            .get(format!("http://{rest_addr}/status"))
            .send()
            .await
            && resp.status().is_success()
        {
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            return Err(Error::QueueRunnerExited);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::ReadyTimeout);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn wait_drained(
    pool: &sqlx::PgPool,
    jobset_id: i32,
    submitted: usize,
    client: &reqwest::Client,
    rest_addr: SocketAddr,
    progress: &mut progress::Progress,
    poll_interval: Duration,
    timeout: Duration,
) -> Result<(), Error> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let unfinished = seed::count_unfinished(pool, jobset_id).await?;
        progress.poll(client, rest_addr, unfinished, submitted).await?;
        if unfinished == 0 {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::DrainTimeout);
        }
        tokio::time::sleep(poll_interval).await;
    }
}

/// So an interrupted run drops `WorkDir`/`TestPg` instead of the OS
/// killing the process with no unwind.
struct Signals {
    sigint: tokio::signal::unix::Signal,
    sigterm: tokio::signal::unix::Signal,
}

impl Signals {
    fn new() -> Result<Self, Error> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            sigint: signal(SignalKind::interrupt())?,
            sigterm: signal(SignalKind::terminate())?,
        })
    }

    async fn wait(&mut self) {
        tokio::select! {
            _ = self.sigint.recv() => {}
            _ = self.sigterm.recv() => {}
        }
    }
}

/// Only reached on the happy path; `kill_on_drop` is the safety net for
/// every other exit.
async fn terminate(child: &mut tokio::process::Child) {
    if let Some(id) = child.id() {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(id).unwrap_or(i32::MAX));
        let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM);
    }
    let graceful = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    if graceful.is_err() {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

async fn collect_drvs(cli: &Cli) -> Result<Vec<PathBuf>, Error> {
    let mut drvs: Vec<PathBuf> = cli.drvs.clone();
    if let Some(drv_file) = &cli.drv_file {
        let content = fs_err::tokio::read_to_string(drv_file).await?;
        drvs.extend(
            content
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from),
        );
    }
    if drvs.is_empty() && cli.eval.is_none() {
        return Err(Error::NoDrvsGiven);
    }
    Ok(drvs)
}

fn write_queue_runner_config(work_dir: &Path, db_url: String) -> Result<PathBuf, Error> {
    let config_path = work_dir.join("queue-runner.toml");
    let config = QueueRunnerToml {
        db_url,
        hydra_data_dir: work_dir.display().to_string(),
        roots_dir: work_dir.join("gcroots").display().to_string(),
    };
    fs_err::write(&config_path, toml::to_string(&config)?)?;
    Ok(config_path)
}

/// `hydra-queue-runner` reads `LOGNAME` unconditionally at startup even
/// though we always set `rootsDir` ourselves.
fn logname() -> Result<String, Error> {
    if let Ok(v) = std::env::var("LOGNAME").or_else(|_| std::env::var("USER")) {
        return Ok(v);
    }
    let output = std::process::Command::new("id").arg("-un").output()?;
    String::from_utf8(output.stdout)
        .map(|s| s.trim().to_owned())
        .map_err(|_| Error::Logname)
}

fn spawn_queue_runner(
    cli: &Cli,
    grpc_addr: SocketAddr,
    rest_addr: SocketAddr,
    config_path: &Path,
    work_dir: &Path,
) -> Result<tokio::process::Child, Error> {
    let mut command = tokio::process::Command::new(&cli.queue_runner_bin);
    command
        .arg("--grpc-bind")
        .arg(grpc_addr.to_string())
        .arg("--rest-bind")
        .arg(rest_addr.to_string())
        .arg("--config-path")
        .arg(config_path)
        .env("LOGNAME", logname()?)
        // Matches nixos-modules/queue-runner-module.nix.
        .env("NIX_REMOTE", "daemon")
        .kill_on_drop(true);
    if !cli.verbose {
        let log_path = work_dir.join("queue-runner.log");
        println!("hydra-queue-runner's own logs are at {}", log_path.display());
        let log_out: std::fs::File = fs_err::File::create(&log_path)?.into();
        let log_err = log_out.try_clone()?;
        command.stdout(log_out).stderr(log_err);
    }
    Ok(command.spawn()?)
}

async fn submit_all(
    cli: &Cli,
    drvs: &[PathBuf],
    work_dir: &Path,
    client: &reqwest::Client,
    rest_addr: SocketAddr,
    jobset_id: i32,
) -> Result<usize, Error> {
    let mut submitted = 0usize;
    for drv in drvs {
        let Some(drv_str) = drv.to_str() else {
            tracing::warn!(?drv, "skipping non-UTF-8 .drv path");
            continue;
        };
        let Some(basename) = submit::basename(drv_str) else {
            tracing::warn!(?drv, "skipping .drv path with no file name");
            continue;
        };
        submit::submit_one(client, rest_addr, jobset_id, basename).await?;
        submitted += 1;
    }

    if let Some(flake) = &cli.eval {
        tracing::info!(flake, "evaluating with nix-eval-jobs");
        let eval_gc_roots_dir = work_dir.join("eval-gcroots");
        fs_err::create_dir_all(&eval_gc_roots_dir)?;
        submitted += eval::stream_submit(
            &cli.nix_eval_jobs_bin,
            flake,
            &eval_gc_roots_dir,
            client,
            rest_addr,
            jobset_id,
        )
        .await?;
    }
    Ok(submitted)
}

fn print_join_hint(cli: &Cli, grpc_addr: SocketAddr) {
    println!("builders can join at any time by running:");
    if cli.grpc_bind_all {
        println!(
            "  HYDRA_PROGRAM_NIX=$(command -v nix) hydra-builder --gateway-endpoint http://<this-host>:{}",
            grpc_addr.port()
        );
        println!(
            "(bound on all interfaces at port {} because --grpc-bind-all was given; substitute this machine's actual reachable address/hostname for <this-host> — {} is a bind address, not something a remote builder can connect to. hydra-lite sets up no authentication for this port: only do this on a network you trust.)",
            grpc_addr.port(),
            grpc_addr.ip()
        );
    } else {
        println!(
            "  HYDRA_PROGRAM_NIX=$(command -v nix) NIX_REMOTE=daemon hydra-builder --gateway-endpoint http://{grpc_addr}"
        );
        println!(
            "(NIX_REMOTE=daemon matters if the builder runs on this same machine, so it doesn't contend with hydra-queue-runner over the local Nix store. This is loopback-only; pass --grpc-bind-all for a builder on another machine.)"
        );
    }
}

async fn run_inner(cli: &Cli, drvs: &[PathBuf]) -> Result<bool, Error> {
    tracing::info!("starting ephemeral postgres");
    let (pg, pool) = test_utils::TestPg::new().await;
    let jobset_id = seed::ensure_jobset(&pool).await?;

    let grpc_addr = grpc_bind_addr(cli)?;
    let rest_addr = free_tcp_addr(std::net::Ipv4Addr::LOCALHOST.into())?;

    let work_dir = WorkDir::create(std::env::temp_dir().join(format!("hydra-lite-{}", std::process::id())))?;
    let config_path = write_queue_runner_config(&work_dir, pg.url())?;

    tracing::info!(%grpc_addr, %rest_addr, "starting hydra-queue-runner");
    let mut child = spawn_queue_runner(cli, grpc_addr, rest_addr, &config_path, &work_dir)?;

    let client = reqwest::Client::new();
    wait_ready(
        &client,
        rest_addr,
        &mut child,
        Duration::from_secs(cli.ready_timeout_secs),
    )
    .await?;

    println!("HYDRA_LITE_GRPC={grpc_addr}");
    println!("HYDRA_LITE_REST={rest_addr}");
    print_join_hint(cli, grpc_addr);

    let submitted = submit_all(cli, drvs, &work_dir, &client, rest_addr, jobset_id).await?;
    tracing::info!(submitted, "builds submitted, waiting for the queue to drain");

    let log_dir = (!cli.no_log_stream).then(|| work_dir.join("build-logs"));
    let mut progress = progress::Progress::new(Duration::from_secs(cli.heartbeat_interval_secs), log_dir);
    wait_drained(
        &pool,
        jobset_id,
        submitted,
        &client,
        rest_addr,
        &mut progress,
        Duration::from_millis(cli.poll_interval_ms),
        Duration::from_secs(cli.drain_timeout_secs),
    )
    .await?;

    let results = seed::final_results(&pool, jobset_id).await?;
    let mut all_succeeded = true;
    for result in &results {
        println!(
            "{} {}",
            if result.succeeded { "OK  " } else { "FAIL" },
            result.drv_path
        );
        all_succeeded &= result.succeeded;
    }

    terminate(&mut child).await;

    Ok(all_succeeded)
}

async fn run(cli: &Cli) -> Result<bool, Error> {
    let drvs = collect_drvs(cli).await?;
    let mut signals = Signals::new()?;

    tokio::select! {
        r = run_inner(cli, &drvs) => r,
        () = signals.wait() => {
            tracing::warn!("received interrupt, shutting down");
            Err(Error::Interrupted)
        }
    }
}

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    let _guard = hydra_tracing::init()?;
    let cli = Cli::parse();

    match run(&cli).await {
        Ok(true) => Ok(()),
        Ok(false) => {
            tracing::error!("one or more builds failed");
            std::process::exit(1);
        }
        Err(e) => Err(e.into()),
    }
}
