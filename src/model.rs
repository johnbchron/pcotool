use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::{DateTimeUtc, asana::AsanaTag};

/// The state of an Asana task as derived from its PCO event.
///
/// This is also embedded as JSON in the task's notes, so that the next sync
/// can tell what changed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CanonTask {
  pub event_id:      String,
  pub name:          String,
  pub due_date:      DateTimeUtc,
  pub resource_tags: HashSet<AsanaTag>,
}

/// The answers given when requesting a resource, as copied into a new task.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResourceAnswers {
  /// The resource's name.
  pub resource: String,
  /// The answered questions, in the order they're asked.
  pub answers:  Vec<QuestionAnswer>,
}

/// A question and its answer.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct QuestionAnswer {
  pub question: String,
  pub answer:   String,
}
