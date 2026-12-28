//! The sync state stored in each task's notes.
//!
//! A task's notes hold its [`CanonTask`] as JSON between `>>>>` and `<<<<`
//! markers inside a `<code>` element. The next sync reads it back to find
//! the task's event and to see what changed.

use std::fmt;

use scraper::{Html, Selector};

use crate::model::CanonTask;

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
pub fn render_notes(state: &CanonTask) -> String {
  let pco_view_task_url = format!(
    "https://calendar.planningcenteronline.com/events/{}",
    state.event_id
  );

  format!(
    "<body><a href=\"{pco_view_task_url}\">PCO Event \
     Link</a>\n\n----------\n<code>{START_MARKER_HTML} {} \
     {END_MARKER_HTML}</code></body>",
    serde_json::to_string(state).unwrap(),
  )
}

/// Reads the state out of a task's notes.
pub fn parse_notes(html_notes: &str) -> Result<CanonTask, StateError> {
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
pub fn replace_state(html_notes: &str, state: &CanonTask) -> String {
  let start =
    html_notes.find(START_MARKER_HTML).unwrap_or(0) + START_MARKER_HTML.len();
  let end = html_notes.find(END_MARKER_HTML).unwrap_or(html_notes.len());

  let mut new_notes = html_notes[..start].to_string();
  new_notes.push_str(&format!(" {} ", serde_json::to_string(state).unwrap()));
  new_notes.push_str(&html_notes[end..]);
  new_notes
}

#[cfg(test)]
mod tests {
  use std::collections::HashSet;

  use super::*;
  use crate::asana::AsanaTag;

  fn state(name: &str) -> CanonTask {
    CanonTask {
      event_id:      "42".to_string(),
      name:          name.to_string(),
      due_date:      "2026-07-05T14:00:00Z".parse().unwrap(),
      resource_tags: HashSet::from([AsanaTag {
        gid:  "1".to_string(),
        name: "MA".to_string(),
      }]),
    }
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
}
