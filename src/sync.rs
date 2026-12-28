//! Carries out [`TaskPlan`]s against Asana.

use color_eyre::eyre::{Result, WrapErr};

use crate::{
  asana::{self, AsanaClient, AsanaTag, StoredState},
  plan::{NewTask, TaskPlan, TaskUpdate},
};

/// Makes the changes in a plan.
pub async fn execute(asana: &AsanaClient, plan: TaskPlan) -> Result<()> {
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
pub fn log_dry_run(plan: &TaskPlan) {
  match plan {
    TaskPlan::Create(new) => tracing::info!(
      event_id = new.event_id,
      name = new.name,
      due_on = %new.due_on,
      tags = ?tag_names(&new.tags),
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
}

#[tracing::instrument(skip_all, fields(event_id = new.event_id))]
async fn create(asana: &AsanaClient, new: NewTask) -> Result<()> {
  let tag_gids: Vec<&str> = new.tags.iter().map(|t| t.gid.as_str()).collect();
  let task = asana
    .create_task(&new.name, &new.html_notes, new.due_on, &tag_gids)
    .await?;

  create_missing_subtasks(asana, &task.gid, &new.subtasks, &[]).await?;

  // only now is the task complete; until this succeeds, later runs will
  // finish its subtasks
  let html_notes =
    asana::replace_state(&task.html_notes, &StoredState::complete(new.state));
  asana
    .update_task(&task.gid, &html_notes, None, None)
    .await
    .wrap_err("failed to mark subtasks as complete")?;

  Ok(())
}

#[tracing::instrument(skip_all, fields(event_id = update.event_id))]
async fn apply_update(asana: &AsanaClient, update: TaskUpdate) -> Result<()> {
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

  let task = asana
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

  Ok(())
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

fn tag_names(tags: &[AsanaTag]) -> Vec<&str> {
  tags.iter().map(|t| t.name.as_str()).collect()
}
