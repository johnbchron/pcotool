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
  args::Args,
  asana::{AsanaClient, MetaTags},
  plan::TaskPlan,
  secrets::Secrets,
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
  let pco_client = Arc::new(pco::client::PcoClient::new(secrets));

  let tags = asana_client
    .get_all_tags()
    .await
    .wrap_err("failed to fetch tags")?;
  let meta_tags = MetaTags::resolve(&tags)?;

  let now = chrono::Utc::now();
  let events =
    pco::find_relevant_events(pco_client, now, now + rules::LOOKAHEAD)
      .await?
      .into_iter()
      .map(|event| rules::canon_task(event, &tags, now))
      .collect::<Vec<_>>();

  tracing::info!("fetching tasks...");
  let tasks = asana_client.get_all_tasks().await?;
  tracing::info!("fetched {} task{}", tasks.len(), s(tasks.len()));
  let tasks = tasks
    .into_iter()
    .filter_map(|t| t.into_linked_task())
    .collect::<Vec<_>>();
  tracing::info!("found {} linked task{}", tasks.len(), s(tasks.len()));

  tracing::info!("planning changes...");
  let plans: Vec<TaskPlan> = events
    .iter()
    .filter_map(|desired| {
      let existing = tasks
        .iter()
        .find(|t| t.canon_task.event_id == desired.event_id);
      plan::plan(desired, existing, &meta_tags)
    })
    .collect();
  let (creates, updates): (Vec<_>, Vec<_>) = plans
    .into_iter()
    .partition(|plan| matches!(plan, TaskPlan::Create(_)));

  tracing::info!(
    "planned changes; {} task{} to create, {} task{} to update",
    creates.len(),
    s(creates.len()),
    updates.len(),
    s(updates.len()),
  );

  if args.dry_run {
    creates.iter().chain(&updates).for_each(sync::log_dry_run);
    tracing::info!("dry run: no changes made");
    return Ok(());
  }

  if !creates.is_empty() {
    tracing::info!("creating tasks...");
  }
  execute_all(&asana_client, creates).await;

  if !updates.is_empty() {
    tracing::info!("updating tasks...");
  }
  execute_all(&asana_client, updates).await;

  Ok(())
}

/// Executes plans concurrently, logging any that fail.
async fn execute_all(asana_client: &Arc<AsanaClient>, plans: Vec<TaskPlan>) {
  let join_handles = plans.into_iter().map(|plan| {
    let asana_client = asana_client.clone();
    tokio::spawn(async move {
      if let Err(e) = sync::execute(&asana_client, plan).await {
        tracing::error!("{e:?}");
      }
    })
  });
  futures::future::join_all(join_handles).await;
}

/// The plural suffix for `count` items.
fn s(count: impl Into<usize>) -> &'static str {
  if count.into() != 1 { "s" } else { "" }
}
