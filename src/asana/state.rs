//! The sync state stored in each task's notes.
//!
//! A task's notes hold its [`StoredState`] as JSON between `>>>>` and `<<<<`
//! markers inside a `<code>` element. The next sync reads it back to find
//! the task's event and to see what changed.

use std::fmt;

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use crate::model::CanonTask;

/// What a task's notes record about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredState {
  /// The task as of the last sync.
  #[serde(flatten)]
  pub task:             CanonTask,
  /// Set from when a task is created until all its subtasks exist. Missing
  /// in tasks created before this was tracked, which count as complete.
  #[serde(default, skip_serializing_if = "is_false")]
  pub subtasks_pending: bool,
}

impl StoredState {
  /// The state of a task that's fully set up.
  pub fn complete(task: CanonTask) -> Self {
    Self {
      task,
      subtasks_pending: false,
    }
  }
}

fn is_false(b: &bool) -> bool { !b }

const START_MARKER: &str = ">>>>";
const END_MARKER: &str = "<<<<";
const START_MARKER_HTML: &str = "&gt;&gt;&gt;&gt;";
const END_MARKER_HTML: &str = "&lt;&lt;&lt;&lt;";

/// Why a task's notes don't hold a readable state.
#[derive(Debug)]
pub enum StateError {
  /// The notes have no `<code>` element, so the task isn't one of ours.
  NoCodeElement,
  MissingStartMarker,
  MissingEndMarker,
  InvalidJson(serde_json::Error),
}

impl fmt::Display for StateError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Self::NoCodeElement => f.write_str("no <code> element"),
      Self::MissingStartMarker => f.write_str("couldn't find start marker"),
      Self::MissingEndMarker => f.write_str("couldn't find end marker"),
      Self::InvalidJson(e) => write!(f, "failed to parse state: {e}"),
    }
  }
}

impl std::error::Error for StateError {}

/// Renders the notes for a new task: a link to the PCO event, then the
/// state.
pub fn render_notes(state: &StoredState) -> String {
  let pco_view_task_url = format!(
    "https://calendar.planningcenteronline.com/events/{}",
    state.task.event_id
  );

  format!(
    "<body><a href=\"{pco_view_task_url}\">PCO Event \
     Link</a>\n\n----------\n<code>{START_MARKER_HTML} {} \
     {END_MARKER_HTML}</code></body>",
    state_json(state),
  )
}

/// Reads the state out of a task's notes.
pub fn parse_notes(html_notes: &str) -> Result<StoredState, StateError> {
  let fragment = Html::parse_fragment(html_notes);
  let selector = Selector::parse("code").unwrap();

  let code_text = fragment
    .select(&selector)
    .next()
    .ok_or(StateError::NoCodeElement)?
    .text()
    .collect::<String>();

  let start = code_text
    .find(START_MARKER)
    .ok_or(StateError::MissingStartMarker)?
    + START_MARKER.len();
  let end = code_text
    .find(END_MARKER)
    .ok_or(StateError::MissingEndMarker)?;

  serde_json::from_str(code_text[start..end].trim())
    .map_err(StateError::InvalidJson)
}

/// Replaces the state in a task's notes, keeping everything around it.
///
/// If the markers are missing, a new state block is added at the end of the
/// notes instead.
pub fn replace_state(html_notes: &str, state: &StoredState) -> String {
  let json = state_json(state);

  if let Some(start) = html_notes.find(START_MARKER_HTML)
    && let Some(len) = html_notes[start..].find(END_MARKER_HTML)
  {
    let end = start + len + END_MARKER_HTML.len();
    return format!(
      "{}{START_MARKER_HTML} {json} {END_MARKER_HTML}{}",
      &html_notes[..start],
      &html_notes[end..]
    );
  }

  let block =
    format!("\n<code>{START_MARKER_HTML} {json} {END_MARKER_HTML}</code>");
  match html_notes.rfind("</body>") {
    Some(i) => format!("{}{block}{}", &html_notes[..i], &html_notes[i..]),
    None => format!("<body>{html_notes}{block}</body>"),
  }
}

/// The state as JSON, escaped for use in HTML notes.
fn state_json(state: &StoredState) -> String {
  serde_json::to_string(state)
    .unwrap()
    .replace('&', "&amp;")
    .replace('<', "&lt;")
    .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
  use std::collections::HashSet;

  use super::*;
  use crate::asana::AsanaTag;

  fn state(name: &str) -> StoredState {
    StoredState::complete(CanonTask {
      event_id:      "42".to_string(),
      name:          name.to_string(),
      due_date:      "2026-07-05T14:00:00Z".parse().unwrap(),
      resource_tags: HashSet::from([AsanaTag {
        gid:  "1".to_string(),
        name: "MA".to_string(),
      }]),
      // as in notes written before answers were synced
      answers:       None,
    })
  }

  #[test]
  fn rendered_notes_parse_back() {
    let notes = render_notes(&state("Service"));

    assert!(notes.contains(
      "<a href=\"https://calendar.planningcenteronline.com/events/42\">"
    ));
    assert_eq!(parse_notes(&notes).unwrap(), state("Service"));
  }

  #[test]
  fn parses_notes_as_asana_returns_them() {
    // Asana wraps notes in <body> and may add markup around the state
    let notes = "<body><a href=\"https://calendar.planningcenteronline.com/\
                 events/42\">PCO Event Link</a>\n\n----------\n<code>&gt;&gt;\
                 &gt;&gt; {\"event_id\":\"42\",\"name\":\"Service\",\
                 \"due_date\":\"2026-07-05T14:00:00Z\",\"resource_tags\":[{\
                 \"gid\":\"1\",\"name\":\"MA\"}]} &lt;&lt;&lt;&lt;</code>\n\
                 Notes added by hand.</body>";

    assert_eq!(parse_notes(notes).unwrap(), state("Service"));
  }

  #[test]
  fn parse_reports_why_notes_are_unreadable() {
    assert!(matches!(
      parse_notes("<body>just notes</body>"),
      Err(StateError::NoCodeElement)
    ));
    assert!(matches!(
      parse_notes("<body><code>let x = 1;</code></body>"),
      Err(StateError::MissingStartMarker)
    ));
    assert!(matches!(
      parse_notes("<body><code>&gt;&gt;&gt;&gt; {}</code></body>"),
      Err(StateError::MissingEndMarker)
    ));
    assert!(matches!(
      parse_notes(
        "<body><code>&gt;&gt;&gt;&gt; nope &lt;&lt;&lt;&lt;</code></body>"
      ),
      Err(StateError::InvalidJson(_))
    ));
  }

  #[test]
  fn replace_state_keeps_surrounding_notes() {
    let notes = render_notes(&state("Service"))
      .replace("</body>", "\nNotes added by hand.</body>");

    let replaced = replace_state(&notes, &state("Sunday Service"));

    assert_eq!(parse_notes(&replaced).unwrap(), state("Sunday Service"));
    assert!(replaced.starts_with("<body><a href="));
    assert!(replaced.ends_with("\nNotes added by hand.</body>"));
  }

  #[test]
  fn replace_state_adds_block_when_markers_are_missing() {
    let notes = "<body>Someone rewrote these notes.</body>";

    let replaced = replace_state(notes, &state("Service"));

    assert!(replaced.starts_with("<body>Someone rewrote these notes.\n<code>"));
    assert_eq!(parse_notes(&replaced).unwrap(), state("Service"));
  }

  #[test]
  fn replace_state_handles_short_or_partial_notes() {
    for notes in ["", "hi", "<body>&lt;&lt;&lt;&lt; &gt;&gt;&gt;&gt;</body>"] {
      let replaced = replace_state(notes, &state("Service"));
      assert_eq!(parse_notes(&replaced).unwrap(), state("Service"));
    }
  }

  #[test]
  fn escapes_html_in_state() {
    let state = state("Kids & Youth <Grades 6-12>");

    let notes = render_notes(&state);
    let replaced = replace_state(&notes, &state);

    assert!(
      notes.contains("Kids &amp; Youth &lt;Grades 6-12&gt;"),
      "{notes}"
    );
    assert_eq!(parse_notes(&notes).unwrap(), state);
    assert_eq!(parse_notes(&replaced).unwrap(), state);
  }

  #[test]
  fn subtasks_pending_round_trips_and_defaults_to_false() {
    let mut pending = state("Service");
    pending.subtasks_pending = true;

    let notes = render_notes(&pending);
    assert!(notes.contains("subtasks_pending"));
    assert_eq!(parse_notes(&notes).unwrap(), pending);

    // complete states don't mention it, matching older notes
    let complete = render_notes(&state("Service"));
    assert!(!complete.contains("subtasks_pending"));
  }
}
