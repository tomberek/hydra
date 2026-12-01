//! Polls `GET /status/machines` to print machine join/leave and job
//! start/finish lines, a periodic heartbeat, and to stream each building
//! step's log via the shared `build-logs` crate. Parsed loosely via
//! [`serde_json::Value`] rather than a DTO, since this is best-effort
//! decoration.
//!
//! A job only gets a line and a log-stream attempt once it has survived
//! one full poll cycle, since a bootstrap chain can have thousands of
//! sub-millisecond derivations.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use build_logs::tailer::{LineKind, TailManager};

use crate::error::Error;

#[derive(Debug)]
pub(crate) struct Progress {
    known_machines: HashSet<String>,
    /// Seen last poll but not yet seen twice in a row.
    pending_jobs: HashMap<String, HashSet<String>>,
    confirmed_jobs: HashMap<String, HashSet<String>>,
    last_heartbeat: tokio::time::Instant,
    heartbeat_interval: Duration,
    log_dir: Option<PathBuf>,
    tails: Arc<TailManager>,
    streaming: HashMap<String, tokio::task::JoinHandle<()>>,
}

impl Progress {
    /// `log_dir` is the queue runner's `hydraDataDir/build-logs`; `None`
    /// disables log streaming.
    pub(crate) fn new(heartbeat_interval: Duration, log_dir: Option<PathBuf>) -> Self {
        Self {
            known_machines: HashSet::new(),
            pending_jobs: HashMap::new(),
            confirmed_jobs: HashMap::new(),
            last_heartbeat: tokio::time::Instant::now(),
            heartbeat_interval,
            log_dir,
            tails: Arc::new(TailManager::new(Duration::from_secs(5))),
            streaming: HashMap::new(),
        }
    }

    pub(crate) async fn poll(
        &mut self,
        client: &reqwest::Client,
        rest_addr: SocketAddr,
        unfinished: i64,
        submitted: usize,
    ) -> Result<(), Error> {
        let body: serde_json::Value = client
            .get(format!("http://{rest_addr}/status/machines"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let Some(machines) = body.get("machines").and_then(serde_json::Value::as_object) else {
            return Ok(());
        };

        let mut building = 0usize;
        let mut seen = HashSet::new();
        for (hostname, machine) in machines {
            seen.insert(hostname.clone());
            if self.known_machines.insert(hostname.clone()) {
                let systems = string_array(machine, "systems").join(",");
                let max_jobs = machine.get("maxJobs").and_then(serde_json::Value::as_u64);
                println!(
                    "+ machine joined: {hostname} (systems=[{systems}], maxJobs={})",
                    max_jobs.unwrap_or_default()
                );
            }

            let jobs: HashSet<String> = string_array(machine, "jobs").into_iter().collect();
            building += jobs.len();

            let (stopped, promoted) = {
                let confirmed = self.confirmed_jobs.entry(hostname.clone()).or_default();
                let pending = self.pending_jobs.entry(hostname.clone()).or_default();

                let stopped: Vec<String> = confirmed.difference(&jobs).cloned().collect();
                let promoted: Vec<String> = pending.intersection(&jobs).cloned().collect();
                let newly_seen: Vec<String> = jobs
                    .iter()
                    .filter(|j| !pending.contains(*j) && !confirmed.contains(*j))
                    .cloned()
                    .collect();

                for job in &stopped {
                    confirmed.remove(job);
                }
                for job in &promoted {
                    pending.remove(job);
                    confirmed.insert(job.clone());
                }
                pending.retain(|j| jobs.contains(j));
                for job in newly_seen {
                    pending.insert(job);
                }

                (stopped, promoted)
            };

            for job in &stopped {
                println!("  {hostname} finished with {job}");
                self.stop_streaming(job);
            }
            for job in &promoted {
                println!("  {hostname} building {job}");
                self.start_streaming(job);
            }
        }

        for hostname in std::mem::take(&mut self.known_machines) {
            if seen.contains(&hostname) {
                self.known_machines.insert(hostname);
            } else {
                println!("- machine left: {hostname}");
                self.confirmed_jobs.remove(&hostname);
                self.pending_jobs.remove(&hostname);
            }
        }

        if self.last_heartbeat.elapsed() >= self.heartbeat_interval {
            self.last_heartbeat = tokio::time::Instant::now();
            let done = submitted.saturating_sub(usize::try_from(unfinished).unwrap_or(usize::MAX));
            println!(
                "... {} machines, {building} building, {done}/{submitted} builds done",
                self.known_machines.len()
            );
        }

        Ok(())
    }

    fn log_path(&self, drv_basename: &str) -> Option<PathBuf> {
        let log_dir = self.log_dir.as_ref()?;
        let drv = harmonia_store_path::StorePath::from_base_path(drv_basename).ok()?;
        Some(build_logs::log_path(log_dir, &drv))
    }

    fn start_streaming(&mut self, drv_basename: &str) {
        let Some(path) = self.log_path(drv_basename) else {
            return;
        };
        if self.streaming.contains_key(drv_basename) {
            return;
        }
        let tails = self.tails.clone();
        let label = drv_basename.to_owned();
        let handle = tokio::spawn(async move {
            // TailManager's File::open doesn't retry, so wait for the file first.
            if !wait_for_log_file(&path, LOG_FILE_WAIT).await {
                return;
            }
            let mut sub = tails.subscribe(&path).await;
            for msg in &sub.backlog {
                print_log_line(&label, msg);
            }
            while let Ok(msg) = sub.rx.recv().await {
                if msg.inner.kind == LineKind::Eof {
                    break;
                }
                print_log_line(&label, &msg);
            }
        });
        self.streaming.insert(drv_basename.to_owned(), handle);
    }

    fn stop_streaming(&mut self, drv_basename: &str) {
        let Some(handle) = self.streaming.remove(drv_basename) else {
            return;
        };
        handle.abort();
        if let Some(path) = self.log_path(drv_basename) {
            self.tails.finish_tail(&path);
        }
    }
}

const LOG_FILE_WAIT: Duration = Duration::from_secs(10);
const LOG_FILE_POLL: Duration = Duration::from_millis(200);

async fn wait_for_log_file(path: &std::path::Path, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if fs_err::tokio::metadata(path).await.is_ok() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(LOG_FILE_POLL).await;
    }
}

fn print_log_line(label: &str, msg: &build_logs::tailer::LineMsg) {
    match msg.inner.kind {
        LineKind::Line => println!("[{label}] {}", msg.inner.line),
        LineKind::Error => eprintln!("[{label}] {}", msg.inner.line),
        LineKind::Eof => {}
    }
}

fn string_array(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect()
}
