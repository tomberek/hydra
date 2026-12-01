//! `PUT /build` needs a `jobset_id`, a foreign key chain through
//! `Jobsets.project` -> `Projects.name` -> `Projects.owner` ->
//! `Users.userName`. No `db` crate helper inserts these, so this is plain
//! idempotent SQL run once at startup.

const USER_NAME: &str = "hydra-lite";
const PROJECT_NAME: &str = "hydra-lite";
const JOBSET_NAME: &str = "lite";

pub(crate) async fn ensure_jobset(pool: &sqlx::PgPool) -> Result<i32, sqlx::Error> {
    sqlx::query(
        "INSERT INTO Users (userName, emailAddress, password) VALUES ($1, $2, '') \
         ON CONFLICT (userName) DO NOTHING",
    )
    .bind(USER_NAME)
    .bind("hydra-lite@localhost")
    .execute(pool)
    .await?;

    sqlx::query(
        "INSERT INTO Projects (name, displayName, owner) VALUES ($1, $1, $1) \
         ON CONFLICT (name) DO NOTHING",
    )
    .bind(PROJECT_NAME)
    .execute(pool)
    .await?;

    sqlx::query(
        "INSERT INTO Jobsets (name, project, emailOverride, nixExprInput, nixExprPath, type) \
         VALUES ($1, $2, '', 'placeholder', 'placeholder', 0) \
         ON CONFLICT (project, name) DO NOTHING",
    )
    .bind(JOBSET_NAME)
    .bind(PROJECT_NAME)
    .execute(pool)
    .await?;

    sqlx::query_scalar("SELECT id FROM Jobsets WHERE project = $1 AND name = $2")
        .bind(PROJECT_NAME)
        .bind(JOBSET_NAME)
        .fetch_one(pool)
        .await
}

pub(crate) async fn count_unfinished(pool: &sqlx::PgPool, jobset_id: i32) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM Builds WHERE jobset_id = $1 AND finished = 0")
        .bind(jobset_id)
        .fetch_one(pool)
        .await
}

#[derive(Debug, Clone)]
pub(crate) struct BuildResult {
    pub(crate) drv_path: String,
    pub(crate) succeeded: bool,
}

/// Read directly from `Builds.buildStatus`: finished builds are dropped
/// from the queue runner's in-memory/REST-visible state.
pub(crate) async fn final_results(
    pool: &sqlx::PgPool,
    jobset_id: i32,
) -> Result<Vec<BuildResult>, sqlx::Error> {
    let rows: Vec<(String, Option<i32>)> =
        sqlx::query_as("SELECT drvPath, buildStatus FROM Builds WHERE jobset_id = $1")
            .bind(jobset_id)
            .fetch_all(pool)
            .await?;

    Ok(rows
        .into_iter()
        .map(|(drv_path, status)| BuildResult {
            drv_path,
            succeeded: status == Some(0),
        })
        .collect())
}
