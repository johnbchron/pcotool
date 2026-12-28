mod client;
pub mod state;
mod tags;

use serde::{Deserialize, Serialize};

pub use self::{
  client::AsanaClient,
  state::{StateError, StoredState, render_notes, replace_state},
  tags::{MetaTags, TagSet},
};
use crate::model::CanonTask;

/// A task from the Asana API.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AsanaTask {
  pub gid:        String,
  pub name:       String,
  pub html_notes: String,
  pub tags:       Vec<AsanaTag>,
}

/// A tag from the Asana API.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, Hash, PartialEq)]
pub struct AsanaTag {
  pub gid:  String,
  pub name: String,
}

impl AsanaTask {
  /// Convert the task into a linked task, if its notes hold a sync state.
  pub fn into_linked_task(self) -> Option<AsanaLinkedTask> {
    match state::parse_notes(&self.html_notes) {
      Ok(state) => Some(AsanaLinkedTask {
        asana_task:       self,
        canon_task:       state.task,
        subtasks_pending: state.subtasks_pending,
      }),
      Err(StateError::NoCodeElement) => None,
      Err(e) => {
        tracing::warn!(
          "failed to read sync state from notes of task {}: {e}",
          self.gid
        );
        None
      }
    }
  }
}

/// A task from the Asana API that has been linked to a PCO event.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AsanaLinkedTask {
  pub asana_task:       AsanaTask,
  pub canon_task:       CanonTask,
  /// Whether the task may still be missing some of its subtasks.
  pub subtasks_pending: bool,
}
