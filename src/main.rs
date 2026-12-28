mod args;
mod asana;
mod model;
mod pco;
mod rules;
mod secrets;
mod setup_tracing;

use std::{collections::HashSet, sync::Arc};

use clap::Parser;
use color_eyre::eyre::{Result, WrapErr};

use self::{
  args::Args,
  asana::{AsanaClient, MetaTags},
  model::CanonTask,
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
  let meta_tags = Arc::new(MetaTags::resolve(&tags)?);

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

  tracing::info!("sorting tasks...");
  let mut tasks_to_update: Vec<(CanonTask, asana::AsanaLinkedTask)> =
    Vec::new();
  let mut tasks_to_create: Vec<CanonTask> = Vec::new();

  for canon_task in events {
    if let Some(task) = tasks
      .iter()
      .find(|t| t.canon_task.event_id == canon_task.event_id)
    {
      tasks_to_update.push((canon_task, task.clone()));
    } else {
      tasks_to_create.push(canon_task);
    }
  }

  let tasks_to_create = tasks_to_create
    .into_iter()
    .filter(|t| !t.resource_tags.is_empty())
    .collect::<Vec<_>>();
  let tasks_to_update = tasks_to_update
    .into_iter()
    .filter(|(t, _)| !t.resource_tags.is_empty())
    .filter(|(canon_task, asana_task)| &asana_task.canon_task != canon_task)
    .collect::<Vec<_>>();

  tracing::info!(
    "sorted tasks; {} task{} to create, {} task{} to update",
    tasks_to_create.len(),
    s(tasks_to_create.len()),
    tasks_to_update.len(),
    s(tasks_to_update.len()),
  );

  if args.dry_run {
    for canon_task in &tasks_to_create {
      tracing::info!(
        event_id = canon_task.event_id,
        name = canon_task.name,
        due_date = %canon_task.due_date,
        resource_tags = ?tag_names(&canon_task.resource_tags),
        "dry run: would create task",
      );
    }
    for (canon_task, task) in &tasks_to_update {
      tracing::info!(
        event_id = canon_task.event_id,
        task_gid = task.asana_task.gid,
        old_name = task.canon_task.name,
        new_name = canon_task.name,
        old_due_date = %task.canon_task.due_date,
        new_due_date = %canon_task.due_date,
        old_resource_tags = ?tag_names(&task.canon_task.resource_tags),
        new_resource_tags = ?tag_names(&canon_task.resource_tags),
        "dry run: would update task",
      );
    }
    tracing::info!("dry run: no changes made");
    return Ok(());
  }

  if !tasks_to_create.is_empty() {
    tracing::info!("creating tasks...");
  }

  let mut join_handles = Vec::new();
  for canon_task in tasks_to_create {
    join_handles.push(tokio::spawn({
      let asana_client = asana_client.clone();
      let meta_tags = meta_tags.clone();
      async move {
        if let Err(e) = asana_client
          .create_task(canon_task, &meta_tags)
          .await
          .wrap_err("failed to create task")
        {
          tracing::error!("{e:?}");
        }
      }
    }));
  }
  futures::future::join_all(join_handles).await;

  if !tasks_to_update.is_empty() {
    tracing::info!("updating tasks...");
  }

  let mut join_handles = Vec::new();
  for (canon_task, task) in tasks_to_update {
    join_handles.push(tokio::spawn({
      let asana_client = asana_client.clone();
      let meta_tags = meta_tags.clone();
      async move {
        if let Err(e) = asana_client
          .update_task(task, canon_task, &meta_tags)
          .await
          .wrap_err("failed to update task")
        {
          tracing::error!("{e:?}");
        }
      }
    }));
  }
  futures::future::join_all(join_handles).await;

  Ok(())
}

/// The plural suffix for `count` items.
fn s(count: impl Into<usize>) -> &'static str {
  if count.into() != 1 { "s" } else { "" }
}

/// Sorted tag names, for readable logs.
fn tag_names(tags: &HashSet<asana::AsanaTag>) -> Vec<&str> {
  let mut names = tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>();
  names.sort_unstable();
  names
}
