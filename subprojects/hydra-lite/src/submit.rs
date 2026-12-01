//! Submitting a single `.drv` to the running `hydra-queue-runner` over its
//! REST API. Shared by direct `.drv` arguments and by [`crate::eval`]'s
//! incremental, as-discovered submission.

use crate::error::Error;

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BuildPayload {
    drv: String,
    jobset_id: i32,
}

pub(crate) fn basename(path: &str) -> Option<&str> {
    path.rsplit('/').next().filter(|s| !s.is_empty())
}

pub(crate) async fn submit_one(
    client: &reqwest::Client,
    rest_addr: std::net::SocketAddr,
    jobset_id: i32,
    drv_basename: &str,
) -> Result<(), Error> {
    client
        .put(format!("http://{rest_addr}/build"))
        .json(&BuildPayload {
            drv: drv_basename.to_owned(),
            jobset_id,
        })
        .send()
        .await?
        .error_for_status()?;
    Ok(())
}
