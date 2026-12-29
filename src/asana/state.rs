//! The parts of a task's notes that the sync writes.
//!
//! A task's notes hold its [`StoredState`] as JSON between `>>>>` and `<<<<`
//! markers inside a `<code>` element. The next sync reads it back to find
//! the task's event and to see what changed.
//!
//! Above the state, the notes show the event's resource answers, starting
//! at a heading and running up to the link to the PCO event.

use std::fmt;

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use crate::model::{CanonTask, ResourceAnswers};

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

const ANSWERS_HEADING: &str = "<h2>Resource Answers</h2>";
const PCO_LINK_START: &str =
  "<a href=\"https://calendar.planningcenteronline.com/events/";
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

/// Renders the notes for a new task: the resource answers, a link to the
/// PCO event, then the state.
pub fn render_notes(state: &StoredState) -> String {
  format!(
    "<body>{}{PCO_LINK_START}{}\">PCO Event \
     Link</a>\n\n----------\n<code>{START_MARKER_HTML} {} \
     {END_MARKER_HTML}</code></body>",
    render_answers(state.task.answers.as_deref().unwrap_or_default()),
    state.task.event_id,
    state_json(state),
  )
}

/// Renders the resource answers section, or nothing if there are no
/// answers.
fn render_answers(answers: &[ResourceAnswers]) -> String {
  if answers.is_empty() {
    return String::new();
  }

  let mut html = ANSWERS_HEADING.to_string();
  for resource in answers {
    html.push_str(&format!(
      "<strong>{}</strong><ul>",
      escape(&resource.resource)
    ));
    for answer in &resource.answers {
      html.push_str(&format!(
        "<li><strong>{}</strong> {}</li>",
        escape(&answer.question),
        escape(&answer.answer)
      ));
    }
    html.push_str("</ul>");
  }
  html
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

/// Updates the parts of a task's notes that the sync writes, keeping
/// everything around them.
pub fn update_notes(html_notes: &str, state: &StoredState) -> String {
  let notes = replace_state(html_notes, state);
  replace_answers(
    &notes,
    &render_answers(state.task.answers.as_deref().unwrap_or_default()),
  )
}

/// Replaces the state in a task's notes, keeping everything around it.
///
/// If the markers are missing, a new state block is added at the end of the
/// notes instead.
fn replace_state(html_notes: &str, state: &StoredState) -> String {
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

/// Replaces the answers section in a task's notes with `section`, keeping
/// everything around it.
///
/// The section runs from its heading up to the PCO link, or failing that
/// the state. If there's no section yet, it goes in front of the PCO link
/// or the state, so it needs [`replace_state`] to have run first.
fn replace_answers(html_notes: &str, section: &str) -> String {
  let end_after = |from: usize| {
    let rest = &html_notes[from..];
    rest
      .find(PCO_LINK_START)
      .or_else(|| rest.find("<code>"))
      .map(|i| from + i)
  };

  let (start, end) = match html_notes.find(ANSWERS_HEADING) {
    Some(start) => {
      let end = end_after(start).unwrap_or(html_notes.len());
      (start, end)
    }
    // replace_state always leaves a state block to go in front of
    None => match end_after(0) {
      Some(i) => (i, i),
      None => return html_notes.to_string(),
    },
  };

  format!("{}{section}{}", &html_notes[..start], &html_notes[end..])
}

/// Escapes text for use in HTML notes.
fn escape(text: &str) -> String {
  text
    .replace('&', "&amp;")
    .replace('<', "&lt;")
    .replace('>', "&gt;")
}

/// The state as JSON, escaped for use in HTML notes.
fn state_json(state: &StoredState) -> String {
  escape(&serde_json::to_string(state).unwrap())
}

#[cfg(test)]
mod tests {
  use std::collections::HashSet;

  use super::*;
  use crate::{
    asana::AsanaTag,
    model::{QuestionAnswer, ResourceAnswers},
  };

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
  fn update_notes_keeps_surrounding_notes() {
    let notes = render_notes(&state("Service"))
      .replace("</body>", "\nNotes added by hand.</body>");

    let replaced = update_notes(&notes, &state("Sunday Service"));

    assert_eq!(parse_notes(&replaced).unwrap(), state("Sunday Service"));
    assert!(replaced.starts_with("<body><a href="));
    assert!(replaced.ends_with("\nNotes added by hand.</body>"));
  }

  #[test]
  fn update_notes_adds_block_when_markers_are_missing() {
    let notes = "<body>Someone rewrote these notes.</body>";

    let replaced = update_notes(notes, &state("Service"));

    assert!(replaced.starts_with("<body>Someone rewrote these notes.\n<code>"));
    assert_eq!(parse_notes(&replaced).unwrap(), state("Service"));
  }

  #[test]
  fn update_notes_handles_short_or_partial_notes() {
    for notes in ["", "hi", "<body>&lt;&lt;&lt;&lt; &gt;&gt;&gt;&gt;</body>"] {
      let replaced = update_notes(notes, &state("Service"));
      assert_eq!(parse_notes(&replaced).unwrap(), state("Service"));
    }
  }

  #[test]
  fn escapes_html_in_state() {
    let state = state("Kids & Youth <Grades 6-12>");

    let notes = render_notes(&state);
    let replaced = update_notes(&notes, &state);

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

  fn with_answers(name: &str, answers: &[(&str, &str, &str)]) -> StoredState {
    let mut state = state(name);
    let mut resources: Vec<ResourceAnswers> = Vec::new();
    for (resource, question, answer) in answers {
      let answer = QuestionAnswer {
        question: question.to_string(),
        answer:   answer.to_string(),
      };
      match resources.iter_mut().find(|r| r.resource == *resource) {
        Some(r) => r.answers.push(answer),
        None => resources.push(ResourceAnswers {
          resource: resource.to_string(),
          answers:  vec![answer],
        }),
      }
    }
    state.task.answers = Some(resources);
    state
  }

  #[test]
  fn renders_answers_above_the_link() {
    let state = with_answers("Service", &[
      ("Main Auditorium", "Using AV?", "Yes"),
      ("Main Auditorium", "Attendance?", "<200 & rising>"),
      ("Room 500", "Setup", "Tables"),
    ]);

    let notes = render_notes(&state);

    assert!(
      notes.starts_with(
        "<body><h2>Resource Answers</h2><strong>Main \
         Auditorium</strong><ul><li><strong>Using AV?</strong> \
         Yes</li><li><strong>Attendance?</strong> &lt;200 &amp; \
         rising&gt;</li></ul><strong>Room \
         500</strong><ul><li><strong>Setup</strong> Tables</li></ul><a href="
      ),
      "{notes}"
    );
    assert_eq!(parse_notes(&notes).unwrap(), state);
  }

  #[test]
  fn renders_no_section_without_answers() {
    let notes = render_notes(&with_answers("Service", &[]));

    assert!(notes.starts_with("<body><a href="), "{notes}");
  }

  #[test]
  fn update_notes_leaves_rendered_notes_unchanged() {
    for state in [
      state("Service"),
      with_answers("Service", &[("Main Auditorium", "Using AV?", "Yes")]),
    ] {
      let notes = render_notes(&state);
      assert_eq!(update_notes(&notes, &state), notes);
    }
  }

  #[test]
  fn update_notes_replaces_answers_and_keeps_hand_written_notes() {
    let old =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "No")]);
    let notes = render_notes(&old)
      .replace("<body>", "<body>Before.\n")
      .replace("</body>", "\nAfter.</body>");
    let new = with_answers("Service", &[
      ("Main Auditorium", "Using AV?", "Yes"),
      ("Room 500", "Setup", "Tables"),
    ]);

    let updated = update_notes(&notes, &new);

    let expected = render_notes(&new)
      .replace("<body>", "<body>Before.\n")
      .replace("</body>", "\nAfter.</body>");
    assert_eq!(updated, expected);
  }

  #[test]
  fn update_notes_adds_answers_to_older_notes() {
    let notes = render_notes(&state("Service"));
    let new =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "Yes")]);

    assert_eq!(update_notes(&notes, &new), render_notes(&new));
  }

  #[test]
  fn update_notes_removes_answers_that_are_gone() {
    let old =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "No")]);
    let new = with_answers("Service", &[]);

    assert_eq!(update_notes(&render_notes(&old), &new), render_notes(&new));
  }

  #[test]
  fn update_notes_without_link_replaces_answers_up_to_state() {
    let old =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "No")]);
    let new =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "Yes")]);
    // someone deleted the link and separator
    let notes = render_notes(&old).replace(
      "<a href=\"https://calendar.planningcenteronline.com/events/42\">PCO \
       Event Link</a>\n\n----------\n",
      "",
    );

    let updated = update_notes(&notes, &new);

    assert_eq!(updated.matches("Resource Answers").count(), 1, "{updated}");
    assert!(updated.contains("Using AV?</strong> Yes</li></ul><code>"));
    assert_eq!(parse_notes(&updated).unwrap(), new);
  }

  #[test]
  fn update_notes_adds_answers_to_rewritten_notes() {
    let new =
      with_answers("Service", &[("Main Auditorium", "Using AV?", "Yes")]);

    let updated =
      update_notes("<body>Someone rewrote these notes.</body>", &new);

    assert!(
      updated.starts_with(
        "<body>Someone rewrote these notes.\n<h2>Resource Answers</h2>"
      ),
      "{updated}"
    );
    assert_eq!(parse_notes(&updated).unwrap(), new);
  }
}
