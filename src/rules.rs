//! The business rules: which PCO events become Asana tasks, and what those
//! tasks look like.

use std::collections::HashSet;

use chrono::{NaiveDate, TimeDelta};
use chrono_tz::Tz;
use phf::{phf_map, phf_set};

use crate::{
  DateTimeUtc,
  asana::TagSet,
  model::{CanonTask, QuestionAnswer, ResourceAnswers},
  pco::{AnsweredRequest, EventSnapshot, RequestedResource},
};

/// How far ahead to look for events.
pub const LOOKAHEAD: TimeDelta = TimeDelta::weeks(8);

/// The local timezone, used to turn times into due dates.
pub const TIMEZONE: Tz = chrono_tz::America::Chicago;

/// Maps PCO resource names to the Asana tag for each one. Events that
/// request none of these resources are ignored.
pub static TRACKED_RESOURCES: phf::Map<&'static str, &'static str> = phf_map! {
  "CONNECT" => "Connect",
  "Kids Auditorium" => "KA",
  "Kids Lobby" => "KA Lobby",
  "Main Auditorium" => "MA",
  "Main Lobby" => "MA Lobby",
  "Room 400" => "400",
  "Room 500" => "500",
  "Second Floor Classroom" => "2nd Floor",

  "ADS Room" => "ADS",
  "Underground Auditorium" => "UA",

  "Digital Recorder" => "Portable",
  "Graphics Computer" => "Portable",
  "Lighting System" => "Portable",
  "Livestream Encoder" => "Portable",
  "Portable Battery" => "Portable",
  "Powerpoint Clicker" => "Portable",
  "Proj. Screen - Large" => "Portable",
  "Proj. Screen - Medium" => "Portable",
  "Projector - Large" => "Portable",
  "Projector - Medium" => "Portable",
  "Projector Accessories" => "Portable",
  "Projector Stand" => "Portable",
  "Sound Box - Large #1" => "Portable",
  "Sound Box - Large #2" => "Portable",
  "Sound Box - Large #3" => "Portable",
  "Sound Box - Small #1" => "Soundbox",
  "Sound Box - Small #2" => "Soundbox",
  "Sound Box - Small #3" => "Soundbox",
  "Sound System - Large" => "Portable",
  "Sound System - Medium" => "Portable",
  "Stage squares" => "Portable",
  "Translation Equip" => "Portable",
  "Video Camera" => "Portable",
};

/// Resources whose question answers are copied into a task's description
/// when it's created. Later changes to the answers aren't copied. Each one
/// costs an extra PCO request per resource request.
pub static ANSWERED_RESOURCES: phf::Set<&'static str> = phf_set! {
  "ADS Room",
  "CONNECT",
  "Kids Auditorium",
  "Kids Lobby",
  "Main Auditorium",
  "Main Lobby",
  "Room 400",
  "Room 500",
  "Second Floor Classroom",
  "Underground Auditorium",

  "Sound System - Large",
  "Sound System - Medium",
};

/// The resource requests whose answers to copy into a new task for an
/// event.
pub fn requests_to_answer(
  resources: &[RequestedResource],
) -> Vec<&RequestedResource> {
  resources
    .iter()
    .filter(|resource| ANSWERED_RESOURCES.contains(resource.name.as_str()))
    .collect()
}

/// The subtasks added to every new task, in order.
pub const SUBTASKS: &[&str] = &[
  "PCO Info",
  "Pre-Production Email",
  "Concept Meeting",
  "Final Meeting",
  "Train/Schedule Tech",
  "Setup Streaming",
  "Equipment List",
  "Equipment Check Out",
  "Equipment Check In",
  "Follow Up",
  "Send recording link",
  "Save to Library",
];

/// Tag added to newly created tasks.
pub const NEW_TAG: &str = "New";
/// Tag added when an event's name changes.
pub const UPDATED_NAME_TAG: &str = "Updated Name";
/// Tag added when an event's tracked resources change.
pub const UPDATED_RESOURCES_TAG: &str = "Updated Resources";
/// Tag added when an event's due date changes.
pub const UPDATED_DUE_DATE_TAG: &str = "Updated Due Date";

/// Builds the [`CanonTask`] for a PCO event.
///
/// `now` is used as the due date for events with no instances.
pub fn canon_task(
  event: EventSnapshot,
  tags: &TagSet,
  now: DateTimeUtc,
) -> CanonTask {
  let name = event.name.unwrap_or_else(|| {
    tracing::warn!("failed to find event name for event: {}", event.id);
    format!("Nameless Asana Event: {}", event.id)
  });

  let earliest_start = event.instance_starts.iter().min().copied();
  let due_date = earliest_start.unwrap_or_else(|| {
    tracing::warn!("failed to find due date for event: {}", event.id);
    now
  });

  let mut resource_tags = HashSet::new();
  for tag_name in event
    .resources
    .iter()
    .filter_map(|resource| TRACKED_RESOURCES.get(resource.name.as_str()))
  {
    match tags.by_name(tag_name) {
      Some(tag) => {
        resource_tags.insert(tag.clone());
      }
      None => tracing::warn!("failed to find tag for resource: {tag_name}"),
    }
  }

  CanonTask {
    event_id: event.id,
    name,
    due_date,
    resource_tags,
  }
}

/// The answers to copy into a new task.
///
/// Section headers and blank answers are left out, and so are resources
/// with no answers left.
pub fn answers(requests: &[AnsweredRequest]) -> Vec<ResourceAnswers> {
  let mut answers: Vec<ResourceAnswers> = requests
    .iter()
    .map(|request| ResourceAnswers {
      resource: request.resource.clone(),
      answers:  request
        .answers
        .iter()
        .filter(|a| a.kind != "section_header")
        .filter_map(|a| {
          let answer = a.answer.as_deref()?.trim();
          (!answer.is_empty()).then(|| QuestionAnswer {
            question: a.question.trim().to_string(),
            answer:   answer.to_string(),
          })
        })
        .collect(),
    })
    .filter(|resource| !resource.answers.is_empty())
    .collect();

  // PCO doesn't return an event's requests in a fixed order, and a resource
  // requested twice with the same answers only needs showing once
  answers.sort();
  answers.dedup();
  answers
}

/// The Asana due date for a due time: its date in [`TIMEZONE`].
pub fn due_on(due_date: DateTimeUtc) -> NaiveDate {
  due_date.with_timezone(&TIMEZONE).date_naive()
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::{asana::AsanaTag, pco::snapshot::Answer};

  fn tag(gid: &str, name: &str) -> AsanaTag {
    AsanaTag {
      gid:  gid.to_string(),
      name: name.to_string(),
    }
  }

  fn time(s: &str) -> DateTimeUtc { s.parse().unwrap() }

  fn event(
    name: Option<&str>,
    starts: &[&str],
    resources: &[&str],
  ) -> EventSnapshot {
    EventSnapshot {
      id:              "42".to_string(),
      name:            name.map(str::to_string),
      instance_starts: starts.iter().map(|s| time(s)).collect(),
      resources:       resources
        .iter()
        .map(|name| RequestedResource {
          request_id: format!("request for {name}"),
          name:       name.to_string(),
        })
        .collect(),
    }
  }

  #[test]
  fn maps_tracked_resources_to_tags() {
    let tags = TagSet::new([
      tag("1", "MA"),
      tag("2", "Portable"),
      tag("3", "Unrelated"),
    ]);
    let event = event(
      Some("Sunday Service"),
      &["2026-07-12T14:00:00Z", "2026-07-05T14:00:00Z"],
      &[
        "Main Auditorium",
        "Projector - Large",
        "Projector - Medium",
        "Coffee Pot",
      ],
    );

    let task = canon_task(event, &tags, time("2026-07-01T00:00:00Z"));

    assert_eq!(task, CanonTask {
      event_id:      "42".to_string(),
      name:          "Sunday Service".to_string(),
      // the earliest instance
      due_date:      time("2026-07-05T14:00:00Z"),
      resource_tags: HashSet::from([tag("1", "MA"), tag("2", "Portable")]),
    });
  }

  #[test]
  fn skips_tracked_resources_without_a_tag() {
    let tags = TagSet::new([tag("1", "MA")]);
    let event = event(Some("x"), &[], &["Main Auditorium", "Room 400"]);

    let task = canon_task(event, &tags, time("2026-07-01T00:00:00Z"));

    assert_eq!(task.resource_tags, HashSet::from([tag("1", "MA")]));
  }

  #[test]
  fn falls_back_for_missing_name_and_instances() {
    let now = time("2026-07-01T00:00:00Z");

    let task = canon_task(event(None, &[], &[]), &TagSet::new([]), now);

    assert_eq!(task.name, "Nameless Asana Event: 42");
    assert_eq!(task.due_date, now);
  }

  fn requested(
    name: &str,
    answers: &[(&str, &str, Option<&str>)],
  ) -> AnsweredRequest {
    AnsweredRequest {
      resource: name.to_string(),
      answers:  answers
        .iter()
        .map(|(question, kind, answer)| Answer {
          question: question.to_string(),
          kind:     kind.to_string(),
          answer:   answer.map(str::to_string),
        })
        .collect(),
    }
  }

  fn answered(resource: &str, answers: &[(&str, &str)]) -> ResourceAnswers {
    ResourceAnswers {
      resource: resource.to_string(),
      answers:  answers
        .iter()
        .map(|(question, answer)| QuestionAnswer {
          question: question.to_string(),
          answer:   answer.to_string(),
        })
        .collect(),
    }
  }

  #[test]
  fn answers_only_configured_resources() {
    let event = event(Some("x"), &[], &[
      "Main Auditorium",
      "Projector - Large",
      "Room 500",
    ]);

    let names: Vec<&str> = requests_to_answer(&event.resources)
      .iter()
      .map(|r| r.name.as_str())
      .collect();

    assert_eq!(names, ["Main Auditorium", "Room 500"]);
  }

  #[test]
  fn copies_answers_that_were_given() {
    let resources = [
      requested("Room 500", &[("Attendance?", "text", Some("40"))]),
      requested("Main Auditorium", &[
        ("Using AV?", "yesno", Some("Yes")),
        ("Sheriff", "section_header", None),
        ("Setup", "paragraph", Some("  ")),
        ("Notes", "text", None),
        (" Attendance? ", "text", Some(" 200\n")),
      ]),
      // everything blank, so it's left out
      requested("Room 400", &[("Setup", "text", Some(""))]),
    ];

    let answers = answers(&resources);

    assert_eq!(answers, vec![
      answered("Main Auditorium", &[
        ("Using AV?", "Yes"),
        ("Attendance?", "200"),
      ]),
      answered("Room 500", &[("Attendance?", "40")]),
    ]);
  }

  #[test]
  fn sorts_and_dedupes_repeated_requests() {
    let resources = [
      requested("Room 500", &[("Attendance?", "text", Some("40"))]),
      requested("Room 500", &[("Attendance?", "text", Some("10"))]),
      requested("Room 500", &[("Attendance?", "text", Some("40"))]),
    ];

    assert_eq!(answers(&resources), vec![
      answered("Room 500", &[("Attendance?", "10")]),
      answered("Room 500", &[("Attendance?", "40")]),
    ]);
  }

  #[test]
  fn due_on_uses_local_date() {
    // 7pm CDT on July 5th is already July 6th in UTC
    assert_eq!(
      due_on(time("2026-07-06T00:00:00Z")),
      NaiveDate::from_ymd_opt(2026, 7, 5).unwrap()
    );
  }
}
