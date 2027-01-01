mod args;
mod asana;
mod model;
mod pco;
mod plan;
mod rules;
mod secrets;
mod setup_tracing;
mod sync;

use std::sync::Arc;

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr};

use self::{
  args::Args, asana::AsanaClient, pco::client::PcoClient, secrets::Secrets,
  sync::Syncer,
};

pub type DateTimeUtc = chrono::DateTime<chrono::Utc>;

#[tokio::main]
async fn main() -> Result<()> {
  let args = Args::parse();

  color_eyre::install()?;
  self::setup_tracing::setup_tracing().wrap_err("failed to setup tracing")?;

  if args.dry_run {
    tracing::info!("dry run: no changes will be made in Asana");
  }

  let secrets = Secrets::new()?;
  let asana_client = Arc::new(AsanaClient::new(secrets.clone()));
  let pco_client = Arc::new(PcoClient::new(secrets));

  let syncer = Syncer::new(asana_client, pco_client, args.dry_run).await?;
  let summary = syncer.sweep().await?;

  tracing::info!(
    created = summary.created,
    updated = summary.updated,
    unchanged = summary.unchanged,
    failed = summary.failed,
    "sync finished{}",
    if args.dry_run {
      " (dry run: no changes made)"
    } else {
      ""
    },
  );

  Ok(())
}
