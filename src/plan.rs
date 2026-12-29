//! Decides what to change in Asana to bring a task in line with its event.
//!
//! Everything here is pure: [`plan`] looks at the desired state and the
//! existing task, and returns the changes without making them.

use std::collections::HashSet;

use chrono::NaiveDate;

use crate::{
  asana::{self, AsanaLinkedTask, AsanaTag, MetaTags, StoredState},
  model::{CanonTask, ResourceAnswers},
  rules,
};

/// The changes needed for one event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskPlan {
  Create(NewTask),
  Update(TaskUpdate),
}

/// A task to create.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTask {
  pub event_id:   String,
  pub name:       String,
  /// The task's state, to write once all subtasks exist.
  pub state:      CanonTask,
  /// The initial notes, with the subtasks marked pending.
  pub html_notes: String,
  pub due_on:     NaiveDate,
  /// Tags to add: the resource tags sorted by GID, then the "New" tag.
  pub tags:       Vec<AsanaTag>,
  /// Subtasks to add, in the order they should appear.
  pub subtasks:   Vec<String>,
}

/// Changes to an existing task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskUpdate {
  pub event_id:    String,
  pub task_gid:    String,
  /// The task's new state.
  pub state:       CanonTask,
  /// The task's notes with the new state embedded. Always written.
  pub html_notes:  String,
  /// The new name, if it changed.
  pub name:        Option<String>,
  /// The new due date, if it changed.
  pub due_on:      Option<NaiveDate>,
  /// The new answers, if they changed. Only shown in the notes.
  pub answers:     Option<Vec<ResourceAnswers>>,
  /// Tags to add, sorted by GID.
  pub add_tags:    Vec<AsanaTag>,
  /// Tags to remove, sorted by GID.
  pub remove_tags: Vec<AsanaTag>,
  /// Subtasks that should exist, in order, for a task that may be missing
  /// some. Empty if the task's subtasks are complete.
  pub subtasks:    Vec<String>,
}

/// Decides what to do for one event, given its desired state and the
/// existing Asana task for it, if any. Returns `None` if nothing needs to
/// change.
pub fn plan(
  desired: &CanonTask,
  existing: Option<&AsanaLinkedTask>,
  meta: &MetaTags,
) -> Option<TaskPlan> {
  match existing {
    None => plan_create(desired, meta).map(TaskPlan::Create),
    Some(existing) => {
      plan_update(desired, existing, meta).map(TaskPlan::Update)
    }
  }
}

fn plan_create(desired: &CanonTask, meta: &MetaTags) -> Option<NewTask> {
  // events that request no tracked resources don't get tasks
  if desired.resource_tags.is_empty() {
    return None;
  }

  let mut tags = sorted(desired.resource_tags.iter().cloned());
  tags.push(meta.new.clone());

  Some(NewTask {
    event_id: desired.event_id.clone(),
    name: desired.name.clone(),
    state: desired.clone(),
    html_notes: asana::render_notes(&StoredState {
      task:             desired.clone(),
      subtasks_pending: true,
    }),
    due_on: rules::due_on(desired.due_date),
    tags,
    subtasks: subtasks(),
  })
}

fn plan_update(
  desired: &CanonTask,
  existing: &AsanaLinkedTask,
  meta: &MetaTags,
) -> Option<TaskUpdate> {
  // a task whose event no longer requests any tracked resources is still
  // updated, so the change gets flagged
  let stored = &existing.canon_task;

  // states stored before answers were synced have none; filling them in
  // updates the notes, but isn't a change to flag
  let answers_changed =
    stored.answers.is_some() && stored.answers != desired.answers;
  let answers_filled_in = stored.answers.is_none()
    && desired.answers.as_ref().is_some_and(|a| !a.is_empty());
  let rest_unchanged = *desired
    == CanonTask {
      answers: desired.answers.clone(),
      ..stored.clone()
    };
  if rest_unchanged
    && !answers_changed
    && !answers_filled_in
    && !existing.subtasks_pending
  {
    return None;
  }

  let name_changed = stored.name != desired.name;
  // only the date matters in Asana; a time change on the same day just
  // updates the stored state
  let due_date_changed =
    rules::due_on(stored.due_date) != rules::due_on(desired.due_date);

  let current_tags: HashSet<AsanaTag> =
    existing.asana_task.tags.iter().cloned().collect();
  let meta_tags = HashSet::from([
    meta.new.clone(),
    meta.updated_name.clone(),
    meta.updated_resources.clone(),
    meta.updated_due_date.clone(),
  ]);

  let mut desired_tags = desired.resource_tags.clone();
  if current_tags.contains(&meta.new) {
    // a task that's still new keeps the "New" tag, and doesn't need any of
    // the "Updated" ones
    desired_tags.insert(meta.new.clone());
  } else {
    let resources_changed =
      current_tags.difference(&meta_tags).collect::<HashSet<_>>()
        != desired_tags.difference(&meta_tags).collect::<HashSet<_>>();

    // the "Updated" flags stay until someone removes them by hand
    if resources_changed
      || answers_changed
      || current_tags.contains(&meta.updated_resources)
    {
      desired_tags.insert(meta.updated_resources.clone());
    }
    if name_changed || current_tags.contains(&meta.updated_name) {
      desired_tags.insert(meta.updated_name.clone());
    }
    if due_date_changed || current_tags.contains(&meta.updated_due_date) {
      desired_tags.insert(meta.updated_due_date.clone());
    }
  }

  Some(TaskUpdate {
    event_id:    desired.event_id.clone(),
    task_gid:    existing.asana_task.gid.clone(),
    state:       desired.clone(),
    html_notes:  asana::replace_state(
      &existing.asana_task.html_notes,
      &StoredState::complete(desired.clone()),
    ),
    name:        name_changed.then(|| desired.name.clone()),
    due_on:      due_date_changed.then(|| rules::due_on(desired.due_date)),
    answers:     (answers_changed || answers_filled_in)
      .then(|| desired.answers.clone().unwrap_or_default()),
    add_tags:    sorted(desired_tags.difference(&current_tags).cloned()),
    remove_tags: sorted(current_tags.difference(&desired_tags).cloned()),
    subtasks:    if existing.subtasks_pending {
      subtasks()
    } else {
      Vec::new()
    },
  })
}

fn subtasks() -> Vec<String> {
  rules::SUBTASKS.iter().map(|s| s.to_string()).collect()
}

fn sorted(tags: impl IntoIterator<Item = AsanaTag>) -> Vec<AsanaTag> {
  let mut tags: Vec<_> = tags.into_iter().collect();
  tags.sort_by(|a, b| a.gid.cmp(&b.gid));
  tags
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::{DateTimeUtc, asana::AsanaTask, model::QuestionAnswer};

  fn tag(gid: &str, name: &str) -> AsanaTag {
    AsanaTag {
      gid:  gid.to_string(),
      name: name.to_string(),
    }
  }

  fn meta() -> MetaTags {
    MetaTags {
      new:               tag("m1", "New"),
      updated_name:      tag("m2", "Updated Name"),
      updated_resources: tag("m3", "Updated Resources"),
      updated_due_date:  tag("m4", "Updated Due Date"),
    }
  }

  fn ma() -> AsanaTag { tag("r1", "MA") }

  fn ka() -> AsanaTag { tag("r2", "KA") }

  fn time(s: &str) -> DateTimeUtc { s.parse().unwrap() }

  fn canon(
    name: &str,
    due_date: &str,
    resource_tags: &[AsanaTag],
  ) -> CanonTask {
    CanonTask {
      event_id:      "42".to_string(),
      name:          name.to_string(),
      due_date:      time(due_date),
      resource_tags: resource_tags.iter().cloned().collect(),
      answers:       Some(Vec::new()),
    }
  }

  /// An existing task whose notes hold `stored` and which has `tags`.
  fn existing(stored: &CanonTask, tags: &[AsanaTag]) -> AsanaLinkedTask {
    AsanaLinkedTask {
      asana_task:       AsanaTask {
        gid:        "t1".to_string(),
        name:       stored.name.clone(),
        html_notes: asana::render_notes(&StoredState::complete(stored.clone())),
        tags:       tags.to_vec(),
      },
      canon_task:       stored.clone(),
      subtasks_pending: false,
    }
  }

  fn update(plan: Option<TaskPlan>) -> TaskUpdate {
    match plan {
      Some(TaskPlan::Update(update)) => update,
      other => panic!("expected an update, got {other:?}"),
    }
  }

  const DUE: &str = "2026-07-05T14:00:00Z";

  #[test]
  fn creates_task_for_event_with_tracked_resources() {
    let desired = canon("Service", "2026-07-06T00:30:00Z", &[ka(), ma()]);

    let Some(TaskPlan::Create(new)) = plan(&desired, None, &meta()) else {
      panic!("expected a create");
    };

    assert_eq!(new.name, "Service");
    // the local date, not the UTC one
    assert_eq!(new.due_on, NaiveDate::from_ymd_opt(2026, 7, 5).unwrap());
    assert_eq!(new.tags, vec![ma(), ka(), meta().new]);
    assert_eq!(new.subtasks.first().map(String::as_str), Some("PCO Info"));
    assert_eq!(new.subtasks.len(), rules::SUBTASKS.len());
    assert_eq!(new.state, desired);
    assert_eq!(
      new.html_notes,
      asana::render_notes(&StoredState {
        task:             desired.clone(),
        subtasks_pending: true,
      })
    );
  }

  #[test]
  fn skips_event_without_tracked_resources() {
    let desired = canon("Service", DUE, &[]);

    assert_eq!(plan(&desired, None, &meta()), None);
  }

  #[test]
  fn skips_unchanged_task() {
    let desired = canon("Service", DUE, &[ma()]);
    let existing = existing(&desired, &[ma()]);

    assert_eq!(plan(&desired, Some(&existing), &meta()), None);
  }

  #[test]
  fn renames_and_flags_task() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", DUE, &[ma()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.task_gid, "t1");
    assert_eq!(update.name.as_deref(), Some("Sunday Service"));
    assert_eq!(update.due_on, None);
    assert_eq!(update.add_tags, vec![meta().updated_name]);
    assert_eq!(update.remove_tags, vec![]);
    assert_eq!(
      update.html_notes,
      asana::replace_state(
        &existing.asana_task.html_notes,
        &StoredState::complete(desired.clone())
      )
    );
  }

  #[test]
  fn new_task_keeps_new_tag_and_gets_no_flags() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", "2026-07-12T14:00:00Z", &[ka()]);
    let existing = existing(&stored, &[ma(), meta().new]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![ka()]);
    assert_eq!(update.remove_tags, vec![ma()]);
  }

  #[test]
  fn swaps_resource_tags_and_flags_task() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Service", DUE, &[ka()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![meta().updated_resources, ka()]);
    assert_eq!(update.remove_tags, vec![ma()]);
  }

  #[test]
  fn keeps_existing_flags() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", DUE, &[ma()]);
    let existing = existing(&stored, &[
      ma(),
      meta().updated_name,
      meta().updated_resources,
    ]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![]);
    assert_eq!(update.remove_tags, vec![]);
  }

  #[test]
  fn removes_tags_it_does_not_manage() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", DUE, &[ma()]);
    let existing = existing(&stored, &[ma(), tag("x1", "Urgent")]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    // a tag added by hand counts as a resource change, and is removed
    assert_eq!(update.add_tags, vec![
      meta().updated_name,
      meta().updated_resources
    ]);
    assert_eq!(update.remove_tags, vec![tag("x1", "Urgent")]);
  }

  #[test]
  fn updated_due_date_tag_is_not_a_resource_change() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", DUE, &[ma()]);
    let existing = existing(&stored, &[ma(), meta().updated_due_date]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![meta().updated_name]);
    assert_eq!(update.remove_tags, vec![]);
  }

  #[test]
  fn updated_due_on_uses_local_date() {
    let stored = canon("Service", DUE, &[ma()]);
    // 7:30pm CDT on July 12th, which is July 13th in UTC
    let desired = canon("Service", "2026-07-13T00:30:00Z", &[ma()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.due_on, NaiveDate::from_ymd_opt(2026, 7, 12));
  }

  #[test]
  fn time_change_on_same_day_only_updates_notes() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Service", "2026-07-05T16:00:00Z", &[ma()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.name, None);
    assert_eq!(update.due_on, None);
    assert_eq!(update.add_tags, vec![]);
    assert_eq!(update.remove_tags, vec![]);
    assert!(update.html_notes.contains("2026-07-05T16:00:00Z"));
  }

  #[test]
  fn date_change_flags_due_date() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Service", "2026-07-12T14:00:00Z", &[ma()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.due_on, NaiveDate::from_ymd_opt(2026, 7, 12));
    assert_eq!(update.add_tags, vec![meta().updated_due_date]);
  }

  #[test]
  fn removing_all_resources_flags_task() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Service", DUE, &[]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![meta().updated_resources]);
    assert_eq!(update.remove_tags, vec![ma()]);
  }

  #[test]
  fn finishes_subtasks_of_partially_created_task() {
    let stored = canon("Service", DUE, &[ma()]);
    let mut existing = existing(&stored, &[ma(), meta().new]);
    existing.subtasks_pending = true;

    let update = update(plan(&stored, Some(&existing), &meta()));

    assert_eq!(update.subtasks.len(), rules::SUBTASKS.len());
    assert_eq!(update.name, None);
    assert_eq!(update.add_tags, vec![]);
    assert_eq!(update.remove_tags, vec![]);
    // the notes no longer mark the subtasks as pending
    assert_eq!(
      asana::state::parse_notes(&update.html_notes).unwrap(),
      StoredState::complete(stored)
    );
  }

  #[test]
  fn ordinary_update_does_not_touch_subtasks() {
    let stored = canon("Service", DUE, &[ma()]);
    let desired = canon("Sunday Service", DUE, &[ma()]);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.subtasks, Vec::<String>::new());
  }

  fn with_answers(mut task: CanonTask, answer: Option<&str>) -> CanonTask {
    task.answers = Some(
      answer
        .map(|answer| ResourceAnswers {
          resource: "Main Auditorium".to_string(),
          answers:  vec![QuestionAnswer {
            question: "Attendance?".to_string(),
            answer:   answer.to_string(),
          }],
        })
        .into_iter()
        .collect(),
    );
    task
  }

  #[test]
  fn changed_answers_flag_resources() {
    let stored = with_answers(canon("Service", DUE, &[ma()]), Some("40"));
    let desired = with_answers(canon("Service", DUE, &[ma()]), Some("200"));
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.answers, desired.answers);
    assert_eq!(update.add_tags, vec![meta().updated_resources]);
    assert_eq!(update.name, None);
    assert_eq!(update.due_on, None);
  }

  #[test]
  fn removed_answers_flag_resources() {
    let stored = with_answers(canon("Service", DUE, &[ma()]), Some("40"));
    let desired = with_answers(canon("Service", DUE, &[ma()]), None);
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.answers, Some(Vec::new()));
    assert_eq!(update.add_tags, vec![meta().updated_resources]);
  }

  #[test]
  fn fills_in_answers_of_older_tasks_without_flagging() {
    let mut stored = canon("Service", DUE, &[ma()]);
    stored.answers = None;
    let desired = with_answers(canon("Service", DUE, &[ma()]), Some("40"));
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.answers, desired.answers);
    assert_eq!(update.add_tags, vec![]);
    assert_eq!(update.remove_tags, vec![]);
  }

  #[test]
  fn older_tasks_without_answers_are_unchanged() {
    let mut stored = canon("Service", DUE, &[ma()]);
    stored.answers = None;
    let desired = canon("Service", DUE, &[ma()]);
    let existing = existing(&stored, &[ma()]);

    assert_eq!(plan(&desired, Some(&existing), &meta()), None);
  }

  #[test]
  fn older_tasks_still_flag_other_changes() {
    let mut stored = canon("Service", DUE, &[ma()]);
    stored.answers = None;
    let desired = with_answers(canon("Sunday", DUE, &[ma()]), Some("40"));
    let existing = existing(&stored, &[ma()]);

    let update = update(plan(&desired, Some(&existing), &meta()));

    assert_eq!(update.add_tags, vec![meta().updated_name]);
  }
}
