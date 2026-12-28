mod asana;
mod pco;
mod secrets;

use std::{collections::HashSet, ops::Deref, sync::Arc};

use color_eyre::eyre::{Context, Error, Result};
use futures::TryStreamExt;
use pco::PcoEventWithRequestedResources;
use secrets::Secrets;
use serde::{Deserialize, Serialize};
use tokio_stream::StreamExt;
use tracing::instrument;

pub type DateTimeUtc = chrono::DateTime<chrono::Utc>;

/// Command-line arguments.
#[derive(Debug, Default)]
struct Args {
  /// Compute and log the sync plan without making changes in Asana.
  dry_run: bool,
}

impl Args {
  fn parse() -> Result<Self> {
    let mut args = Self::default();
    for arg in std::env::args().skip(1) {
      match arg.as_str() {
        "--dry-run" => args.dry_run = true,
        other => {
          return Err(color_eyre::eyre::eyre!(
            "unknown argument: {other:?} (usage: pcotool [--dry-run])"
          ));
        }
      }
    }
    Ok(args)
  }
}

fn setup_tracing() {
  use tracing_error::ErrorLayer;
  use tracing_subscriber::{fmt, prelude::*, EnvFilter};

  let fmt_layer = fmt::layer().with_target(false);
  let filter_layer = EnvFilter::try_from_default_env()
    .or_else(|_| EnvFilter::try_new("pcotool=debug"))
    .unwrap();

  tracing_subscriber::registry()
    .with(filter_layer)
    .with(fmt_layer)
    .with(ErrorLayer::default())
    .init();
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CanonTask {
  event_id:      String,
  name:          String,
  due_date:      DateTimeUtc,
  resource_tags: HashSet<asana::AsanaTag>,
}

async fn pco_items_to_canon_task(
  event: PcoEventWithRequestedResources,
  asana_client: impl Deref<Target = asana::AsanaClient>,
) -> Result<CanonTask> {
  let name = event.event.get_attribute("name").unwrap_or_else(|| {
    tracing::warn!("failed to find event name for event: {}", event.event.id);
    format!("Nameless Asana Event: {}", event.event.id)
  });

  let due_date = event
    .instances
    .iter()
    .filter_map(|i| {
      i.get_attribute("starts_at")
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
    })
    .min()
    .unwrap_or_else(|| {
      tracing::warn!("failed to find due date for event: {}", event.event.id);
      chrono::Utc::now().into()
    });

  let resource_names = event
    .requested_resources
    .iter()
    .filter_map(|r| {
      let name = r.get_attribute("name");
      if name.is_none() {
        tracing::warn!("failed to find resource name for resource: {}", r.id);
      }
      name
    })
    .filter_map(|name| crate::asana::TRACKED_RESOURCES.get(name.as_str()))
    .map(|v| v.to_string())
    .collect::<Vec<String>>();

  let mut resource_tags = Vec::new();
  for resource in resource_names {
    let tag = asana_client.find_tag_by_name(&resource).await?;
    match tag {
      Some(tag) => resource_tags.push(tag),
      None => tracing::warn!("failed to find tag for resource: {}", resource),
    }
  }
  let resource_tags = resource_tags.into_iter().collect();

  Ok(CanonTask {
    event_id: event.event.id.clone(),
    name,
    due_date: due_date.into(),
    resource_tags,
  })
}

#[tokio::main]
#[instrument]
async fn main() -> Result<()> {
  setup_tracing();
  color_eyre::install()?;

  let args = Args::parse()?;
  if args.dry_run {
    tracing::info!("dry run: no changes will be made in Asana");
  }

  let secrets = Secrets::new()?;
  let asana_client = Arc::new(crate::asana::AsanaClient::new(secrets.clone()));
  let pco_client = Arc::new(pco::client::PcoClient::new(secrets));
  let events = futures::stream::iter(
    pco::find_relevant_events(pco_client).await?.into_iter(),
  )
  .then(|item| {
    let asana_client = asana_client.clone();
    pco_items_to_canon_task(item, asana_client)
  })
  .try_collect::<Vec<_>>()
  .await?;

  tracing::info!("fetching tasks...");
  let tasks = asana_client.get_all_tasks().await?;
  tracing::info!("fetched {} task{}", tasks.len(), s(tasks.len()));
  let tasks = tasks
    .into_iter()
    .filter_map(|t| t.into_linked_task())
    .collect::<Vec<_>>();
  tracing::info!("fetched {} task{}", tasks.len(), s(tasks.len()));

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
      async move {
        async move {
          asana_client
            .create_task(canon_task)
            .await
            .wrap_err("failed to create task")?;
          Ok::<_, Error>(())
        }
        .await
        .map_err(|e| {
          tracing::error!("{:?}", e);
        })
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
      async move {
        async move {
          asana_client
            .update_task(task, canon_task)
            .await
            .wrap_err("failed to update task")?;
          Ok::<_, Error>(())
        }
        .await
        .map_err(|e| {
          tracing::error!("{:?}", e);
        })
      }
    }));
  }
  futures::future::join_all(join_handles).await;

  Ok(())
}

fn s(count: impl Into<usize>) -> &'static str {
  if count.into() != 1 {
    "s"
  } else {
    ""
  }
}

/// Sorted tag names, for readable logs.
fn tag_names(tags: &HashSet<asana::AsanaTag>) -> Vec<&str> {
  let mut names = tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>();
  names.sort_unstable();
  names
}
