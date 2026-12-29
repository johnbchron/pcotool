//! The business rules: which PCO events become Asana tasks, and what those
//! tasks look like.

use std::collections::HashSet;

use chrono::{NaiveDate, TimeDelta};
use chrono_tz::Tz;
use phf::{phf_map, phf_set};

use crate::{DateTimeUtc, asana::TagSet, model::CanonTask, pco::EventSnapshot};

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

/// Resources whose question answers are copied into the task. Each one
/// costs an extra PCO request per resource request.
pub static ANSWERED_RESOURCES: phf::Set<&'static str> = phf_set! {};

/// Whether to copy the answers to a resource's questions into tasks.
pub fn wants_answers(resource_name: &str) -> bool {
  ANSWERED_RESOURCES.contains(resource_name)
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

/// The Asana due date for a due time: its date in [`TIMEZONE`].
pub fn due_on(due_date: DateTimeUtc) -> NaiveDate {
  due_date.with_timezone(&TIMEZONE).date_naive()
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::{asana::AsanaTag, pco::RequestedResource};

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
          name:    name.to_string(),
          answers: Vec::new(),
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

  #[test]
  fn due_on_uses_local_date() {
    // 7pm CDT on July 5th is already July 6th in UTC
    assert_eq!(
      due_on(time("2026-07-06T00:00:00Z")),
      NaiveDate::from_ymd_opt(2026, 7, 5).unwrap()
    );
  }
}
