//! Keeps Asana tasks in line with PCO events.
//!
//! The unit of work is [`Syncer::reconcile`], which brings one event's task
//! up to date. A [`Syncer::sweep`] reconciles every event in the lookahead
//! window.

use std::{
  collections::{HashMap, hash_map::Entry},
  sync::Arc,
};

use color_eyre::eyre::{Result, WrapErr};
use futures::StreamExt;
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};

use crate::{
  DateTimeUtc,
  asana::{
    self, AsanaClient, AsanaLinkedTask, AsanaTag, MetaTags, StoredState, TagSet,
  },
  model::ResourceAnswers,
  pco::{self, EventSnapshot, client::PcoClient},
  plan::{self, NewTask, TaskPlan, TaskUpdate},
  rules,
};

/// How many events to reconcile at once. Requests are also limited by each
/// client.
const CONCURRENCY: usize = 10;

/// What reconciling an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
  Unchanged,
  Created,
  Updated,
}

/// Counts of what a sweep did.
#[derive(Clone, Copy, Debug, Default)]
pub struct SweepSummary {
  pub unchanged: usize,
  pub created:   usize,
  pub updated:   usize,
  pub failed:    usize,
}

/// Syncs PCO events into Asana tasks.
pub struct Syncer {
  asana:   Arc<AsanaClient>,
  pco:     Arc<PcoClient>,
  tags:    TagSet,
  meta:    MetaTags,
  /// Linked tasks by event ID, kept up to date as tasks change.
  tasks:   RwLock<HashMap<String, AsanaLinkedTask>>,
  /// Makes reconciles of the same event wait for each other, so that an
  /// event can't get two tasks.
  locks:   EventLocks,
  /// Log plans instead of carrying them out.
  dry_run: bool,
}

impl Syncer {
  /// Loads the tags and the existing tasks from Asana.
  pub async fn new(
    asana: Arc<AsanaClient>,
    pco: Arc<PcoClient>,
    dry_run: bool,
  ) -> Result<Self> {
    let tags = asana
      .get_all_tags()
      .await
      .wrap_err("failed to fetch tags")?;
    let meta = MetaTags::resolve(&tags)?;

    tracing::info!("fetching tasks...");
    let tasks = asana
      .get_all_tasks()
      .await
      .wrap_err("failed to fetch tasks")?;
    let total = tasks.len();
    let mut by_event: HashMap<String, AsanaLinkedTask> = HashMap::new();
    for task in tasks.into_iter().filter_map(|t| t.into_linked_task()) {
      match by_event.entry(task.canon_task.event_id.clone()) {
        // the first task for an event wins, matching Asana's ordering
        Entry::Occupied(first) => tracing::warn!(
          event_id = first.key(),
          kept = first.get().asana_task.gid,
          ignored = task.asana_task.gid,
          "found more than one task for an event",
        ),
        Entry::Vacant(slot) => {
          slot.insert(task);
        }
      }
    }
    tracing::info!(total, linked = by_event.len(), "fetched tasks");

    Ok(Self {
      asana,
      pco,
      tags,
      meta,
      tasks: RwLock::new(by_event),
      locks: EventLocks::default(),
      dry_run,
    })
  }

  /// Brings one event's task in line with the event.
  #[tracing::instrument(skip_all, fields(event_id = event.id))]
  pub async fn reconcile(
    &self,
    event: EventSnapshot,
    now: DateTimeUtc,
  ) -> Result<Outcome> {
    let _guard = self.locks.lock(&event.id).await;

    let resources = event.resources.clone();
    let desired = rules::canon_task(event, &self.tags, now);
    let existing = self.tasks.read().await.get(&desired.event_id).cloned();

    let Some(mut plan) = plan::plan(&desired, existing.as_ref(), &self.meta)
    else {
      return Ok(Outcome::Unchanged);
    };
    // answers are only recorded when a task is created, so they're only
    // fetched then
    if let TaskPlan::Create(new) = &mut plan {
      let requests = rules::requests_to_answer(&resources);
      let answered = pco::fetch_answers(&self.pco, &requests)
        .await
        .wrap_err("failed to fetch resource answers")?;
      new.answers = rules::answers(&answered);
    }
    let outcome = match plan {
      TaskPlan::Create(_) => Outcome::Created,
      TaskPlan::Update(_) => Outcome::Updated,
    };

    if self.dry_run {
      log_dry_run(&plan);
      return Ok(outcome);
    }

    let task = execute(&self.asana, plan).await?;
    self.tasks.write().await.insert(desired.event_id, task);

    Ok(outcome)
  }

  /// Reconciles every event in the lookahead window. Failures are logged
  /// and counted, and don't stop the sweep.
  pub async fn sweep(&self) -> Result<SweepSummary> {
    let now = chrono::Utc::now();
    let events =
      pco::find_relevant_events(self.pco.clone(), now, now + rules::LOOKAHEAD)
        .await?;
    tracing::info!(events = events.len(), "fetched events");

    let outcomes: Vec<Result<Outcome>> = futures::stream::iter(events)
      .map(|event| self.reconcile(event, now))
      .buffer_unordered(CONCURRENCY)
      .collect()
      .await;

    let mut summary = SweepSummary::default();
    for outcome in outcomes {
      match outcome {
        Ok(Outcome::Unchanged) => summary.unchanged += 1,
        Ok(Outcome::Created) => summary.created += 1,
        Ok(Outcome::Updated) => summary.updated += 1,
        Err(e) => {
          tracing::error!("{e:?}");
          summary.failed += 1;
        }
      }
    }
    Ok(summary)
  }
}

/// A lock per event ID.
#[derive(Default)]
struct EventLocks {
  locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl EventLocks {
  /// Waits until no one else holds the lock for `event_id`, then takes it.
  async fn lock(&self, event_id: &str) -> OwnedMutexGuard<()> {
    let lock = self
      .locks
      .lock()
      .expect("event lock map poisoned")
      .entry(event_id.to_string())
      .or_default()
      .clone();
    lock.lock_owned().await
  }
}

/// Makes the changes in a plan, and returns the task as it now is.
async fn execute(
  asana: &AsanaClient,
  plan: TaskPlan,
) -> Result<AsanaLinkedTask> {
  match plan {
    TaskPlan::Create(new) => {
      create(asana, new).await.wrap_err("failed to create task")
    }
    TaskPlan::Update(update) => apply_update(asana, update)
      .await
      .wrap_err("failed to update task"),
  }
}

/// Logs what a plan would do, without doing it.
fn log_dry_run(plan: &TaskPlan) {
  match plan {
    TaskPlan::Create(new) => tracing::info!(
      event_id = new.event_id,
      name = new.name,
      due_on = %new.due_on,
      tags = ?tag_names(&new.tags),
      answers = ?answer_counts(&new.answers),
      subtasks = new.subtasks.len(),
      "dry run: would create task",
    ),
    TaskPlan::Update(update) => tracing::info!(
      event_id = update.event_id,
      task_gid = update.task_gid,
      name = ?update.name,
      due_on = ?update.due_on.map(|d| d.to_string()),
      add_tags = ?tag_names(&update.add_tags),
      remove_tags = ?tag_names(&update.remove_tags),
      subtasks = update.subtasks.len(),
      "dry run: would update task",
    ),
  }

  let TaskPlan::Create(new) = plan else {
    return;
  };
  for resource in &new.answers {
    for answer in &resource.answers {
      tracing::debug!(
        resource = resource.resource,
        question = answer.question,
        answer = answer.answer,
        "dry run: answer",
      );
    }
  }
}

#[tracing::instrument(skip_all, fields(event_id = new.event_id))]
async fn create(asana: &AsanaClient, new: NewTask) -> Result<AsanaLinkedTask> {
  let tag_gids: Vec<&str> = new.tags.iter().map(|t| t.gid.as_str()).collect();
  let task = asana
    .create_task(&new.name, &new.html_notes(), new.due_on, &tag_gids)
    .await?;

  create_missing_subtasks(asana, &task.gid, &new.subtasks, &[]).await?;

  // only now is the task complete; until this succeeds, later runs will
  // finish its subtasks
  let html_notes = asana::replace_state(
    &task.html_notes,
    &StoredState::complete(new.state.clone()),
  );
  let task = asana
    .update_task(&task.gid, &html_notes, None, None)
    .await
    .wrap_err("failed to mark subtasks as complete")?;

  Ok(AsanaLinkedTask {
    asana_task:       task,
    canon_task:       new.state,
    subtasks_pending: false,
  })
}

#[tracing::instrument(skip_all, fields(event_id = update.event_id))]
async fn apply_update(
  asana: &AsanaClient,
  update: TaskUpdate,
) -> Result<AsanaLinkedTask> {
  // subtasks first, so that the notes only stop marking them pending once
  // they all exist
  if !update.subtasks.is_empty() {
    let existing: Vec<String> = asana
      .list_subtasks(&update.task_gid)
      .await?
      .into_iter()
      .map(|t| t.name)
      .collect();
    create_missing_subtasks(
      asana,
      &update.task_gid,
      &update.subtasks,
      &existing,
    )
    .await?;
  }

  let mut task = asana
    .update_task(
      &update.task_gid,
      &update.html_notes,
      update.name.as_deref(),
      update.due_on,
    )
    .await?;

  for tag in &update.remove_tags {
    asana
      .remove_tag_from_task(&task.gid, &tag.gid)
      .await
      .wrap_err("failed to remove tag from task")?;
  }
  for tag in &update.add_tags {
    asana
      .add_tag_to_task(&task.gid, &tag.gid)
      .await
      .wrap_err("failed to add tag to task")?;
  }

  // the update's response predates the tag changes
  task.tags.retain(|t| !update.remove_tags.contains(t));
  task.tags.extend(update.add_tags);

  Ok(AsanaLinkedTask {
    asana_task:       task,
    canon_task:       update.state,
    subtasks_pending: false,
  })
}

/// Creates the subtasks in `names` that aren't in `existing`.
async fn create_missing_subtasks(
  asana: &AsanaClient,
  task_gid: &str,
  names: &[String],
  existing: &[String],
) -> Result<()> {
  // new subtasks go to the top of the list, so add them in reverse
  for name in names.iter().rev().filter(|n| !existing.contains(n)) {
    asana
      .create_subtask(task_gid, name)
      .await
      .wrap_err("failed to create subtask")?;
  }
  Ok(())
}

/// Each resource with how many answers it has, for logging.
fn answer_counts(answers: &[ResourceAnswers]) -> Vec<String> {
  answers
    .iter()
    .map(|r| format!("{} ({})", r.resource, r.answers.len()))
    .collect()
}

fn tag_names(tags: &[AsanaTag]) -> Vec<&str> {
  tags.iter().map(|t| t.name.as_str()).collect()
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use super::*;

  #[tokio::test]
  async fn event_locks_serialize_the_same_event_only() {
    let locks = EventLocks::default();
    let short = Duration::from_millis(20);

    let _held = locks.lock("42").await;

    assert!(
      tokio::time::timeout(short, locks.lock("42")).await.is_err(),
      "a second lock on the same event should wait"
    );
    assert!(
      tokio::time::timeout(short, locks.lock("43")).await.is_ok(),
      "a lock on another event shouldn't wait"
    );
  }
}
