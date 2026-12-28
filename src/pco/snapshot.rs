use chrono::DateTime;

use super::client::PcoObject;
use crate::DateTimeUtc;

/// A PCO event with the details the sync cares about, parsed out of the
/// JSON:API objects it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventSnapshot {
  /// The PCO event ID.
  pub id:              String,
  /// The event's name, if it has one.
  pub name:            Option<String>,
  /// Start times of the event's instances that were fetched.
  pub instance_starts: Vec<DateTimeUtc>,
  /// Names of the resources requested for the event.
  pub resource_names:  Vec<String>,
}

impl EventSnapshot {
  /// Builds a snapshot from an event, its instances and its requested
  /// resources.
  pub fn from_objects(
    event: &PcoObject,
    instances: &[PcoObject],
    resources: &[PcoObject],
  ) -> Self {
    let instance_starts = instances
      .iter()
      .filter_map(|i| i.get_attribute("starts_at"))
      .filter_map(|s| DateTime::parse_from_rfc3339(&s).ok())
      .map(|dt| dt.to_utc())
      .collect();

    let resource_names = resources
      .iter()
      .filter_map(|r| {
        let name = r.get_attribute("name");
        if name.is_none() {
          tracing::warn!("failed to find resource name for resource: {}", r.id);
        }
        name
      })
      .collect();

    Self {
      id: event.id.clone(),
      name: event.get_attribute("name"),
      instance_starts,
      resource_names,
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn object(json: serde_json::Value) -> PcoObject {
    serde_json::from_value(json).unwrap()
  }

  #[test]
  fn parses_event_instances_and_resources() {
    let event = object(serde_json::json!({
      "type": "Event",
      "id": "42",
      "attributes": { "name": "Sunday Service" },
    }));
    let instances = [
      object(serde_json::json!({
        "type": "EventInstance",
        "id": "1",
        "attributes": { "starts_at": "2026-07-05T14:00:00-05:00" },
      })),
      // instances with missing or malformed start times are skipped
      object(serde_json::json!({
        "type": "EventInstance",
        "id": "2",
        "attributes": { "starts_at": "not a date" },
      })),
      object(serde_json::json!({ "type": "EventInstance", "id": "3" })),
    ];
    let resources = [
      object(serde_json::json!({
        "type": "Resource",
        "id": "7",
        "attributes": { "name": "Main Auditorium" },
      })),
      object(serde_json::json!({ "type": "Resource", "id": "8" })),
    ];

    let snapshot = EventSnapshot::from_objects(&event, &instances, &resources);

    assert_eq!(snapshot, EventSnapshot {
      id:              "42".to_string(),
      name:            Some("Sunday Service".to_string()),
      instance_starts: vec!["2026-07-05T19:00:00Z".parse().unwrap()],
      resource_names:  vec!["Main Auditorium".to_string()],
    });
  }
}
