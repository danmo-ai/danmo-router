//! All-in-one process for local development. Prefer split binaries in production.
use anyhow::Result;
use danmo_server::{all_in_one_router, init_tracing, load_all_in_one_config, serve, PortalDirs};

#[tokio::main]
async fn main() -> Result<()> {
    init_tracing();
    let (config, pool) = load_all_in_one_config().await?;
    let portals = PortalDirs::from_env();
    let app = all_in_one_router(pool, config.clone(), &portals);
    serve("danmo-router", &config, app).await
}
