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
  /// Answers to the questions of the event's resources, for the resources
  /// the rules copy answers for.
  ///
  /// `None` only in states stored before answers were synced, so that
  /// adding them to existing tasks isn't flagged as a change.
  #[serde(default)]
  pub answers:       Option<Vec<ResourceAnswers>>,
}

/// The answers given when requesting a resource.
#[derive(
  Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord,
)]
pub struct ResourceAnswers {
  /// The resource's name.
  pub resource: String,
  /// The answered questions, in the order they're asked.
  pub answers:  Vec<QuestionAnswer>,
}

/// A question and its answer.
#[derive(
  Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord,
)]
pub struct QuestionAnswer {
  pub question: String,
  pub answer:   String,
}
