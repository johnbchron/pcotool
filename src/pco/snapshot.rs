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
  /// The resources requested for the event, one per resource request.
  pub resources:       Vec<RequestedResource>,
}

/// A resource requested for an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestedResource {
  /// The ID of the resource request.
  pub request_id: String,
  /// The resource's name.
  pub name:       String,
}

/// The answers given when requesting a resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsweredRequest {
  /// The resource's name.
  pub resource: String,
  /// The answers to the resource's questions, in the order the questions
  /// are asked.
  pub answers:  Vec<Answer>,
}

/// An answer to one of a resource's questions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
  /// The question, as it was worded when it was answered.
  pub question: String,
  /// The kind of question, e.g. `text`, `yesno` or `section_header`.
  pub kind:     String,
  /// The answer formatted for display, if there is one.
  pub answer:   Option<String>,
}

impl EventSnapshot {
  /// Builds a snapshot from an event, its instances and its requested
  /// resources.
  pub fn from_objects(
    event: &PcoObject,
    instances: &[PcoObject],
    resources: Vec<RequestedResource>,
  ) -> Self {
    let instance_starts = instances
      .iter()
      .filter_map(|i| i.get_attribute("starts_at"))
      .filter_map(|s| DateTime::parse_from_rfc3339(&s).ok())
      .map(|dt| dt.to_utc())
      .collect();

    Self {
      id: event.id.clone(),
      name: event.get_attribute("name"),
      instance_starts,
      resources,
    }
  }
}

impl RequestedResource {
  /// Builds a requested resource from a resource request and its resource.
  /// Returns `None` if the resource has no name.
  pub fn from_objects(
    request: &PcoObject,
    resource: &PcoObject,
  ) -> Option<Self> {
    let Some(name) = resource.get_attribute("name") else {
      tracing::warn!(
        "failed to find resource name for resource: {}",
        resource.id
      );
      return None;
    };

    Some(Self {
      request_id: request.id.clone(),
      name,
    })
  }
}

impl AnsweredRequest {
  /// Builds the answers to a resource request from its `EventResourceAnswer`
  /// objects.
  pub fn from_objects(
    resource: &RequestedResource,
    answers: &[PcoObject],
  ) -> Self {
    let mut answers: Vec<(i64, Answer)> =
      answers.iter().filter_map(Answer::from_object).collect();
    answers.sort_by_key(|(position, _)| *position);

    Self {
      resource: resource.name.clone(),
      answers:  answers.into_iter().map(|(_, answer)| answer).collect(),
    }
  }
}

impl Answer {
  /// Parses an `EventResourceAnswer`, along with its question's position.
  fn from_object(object: &PcoObject) -> Option<(i64, Self)> {
    let attributes = object.attributes.as_ref()?;
    let Some(question) = attributes.get("question") else {
      tracing::warn!("failed to find question for answer: {}", object.id);
      return None;
    };
    let text = |key: &str| Some(question.get(key)?.as_str()?.to_string());

    let answer = match attributes.get("answer") {
      None | Some(serde_json::Value::Null) => None,
      Some(serde_json::Value::String(s)) => Some(s.clone()),
      // multiple-choice answers may come as a list
      Some(serde_json::Value::Array(items)) => Some(
        items
          .iter()
          .map(|item| match item {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
          })
          .collect::<Vec<_>>()
          .join(", "),
      ),
      Some(other) => Some(other.to_string()),
    };

    let position = question
      .get("position")
      .and_then(serde_json::Value::as_i64)
      .unwrap_or(i64::MAX);

    Some((position, Self {
      question: text("question").unwrap_or_default(),
      kind: text("kind").unwrap_or_default(),
      answer,
    }))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn object(json: serde_json::Value) -> PcoObject {
    serde_json::from_value(json).unwrap()
  }

  #[test]
  fn parses_event_instances() {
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

    let snapshot = EventSnapshot::from_objects(&event, &instances, Vec::new());

    assert_eq!(snapshot, EventSnapshot {
      id:              "42".to_string(),
      name:            Some("Sunday Service".to_string()),
      instance_starts: vec!["2026-07-05T19:00:00Z".parse().unwrap()],
      resources:       Vec::new(),
    });
  }

  #[test]
  fn parses_requested_resource() {
    let request = object(serde_json::json!({
      "type": "EventResourceRequest",
      "id": "5",
    }));
    let resource = object(serde_json::json!({
      "type": "Resource",
      "id": "7",
      "attributes": { "name": "Main Auditorium" },
    }));
    let unnamed = object(serde_json::json!({ "type": "Resource", "id": "8" }));

    assert_eq!(
      RequestedResource::from_objects(&request, &resource),
      Some(RequestedResource {
        request_id: "5".to_string(),
        name:       "Main Auditorium".to_string(),
      })
    );
    assert_eq!(RequestedResource::from_objects(&request, &unnamed), None);
  }

  #[test]
  fn parses_resource_and_answers_in_question_order() {
    let resource = RequestedResource {
      request_id: "5".to_string(),
      name:       "Main Auditorium".to_string(),
    };
    let answer = |id: &str, position: i64, kind: &str, answer| {
      object(serde_json::json!({
        "type": "EventResourceAnswer",
        "id": id,
        "attributes": {
          "answer": answer,
          "question": {
            "question": format!("Question {id}"),
            "kind": kind,
            "position": position,
          },
        },
      }))
    };
    let answers = [
      answer("b", 32768, "yesno", serde_json::json!("Yes")),
      answer("a", 16384, "text", serde_json::json!("30 minutes")),
      answer("c", 49152, "dropdown", serde_json::json!(["8 ft", "10 ft"])),
      answer("d", 65536, "section_header", serde_json::Value::Null),
    ];

    let answered = AnsweredRequest::from_objects(&resource, &answers);

    assert_eq!(answered, AnsweredRequest {
      resource: "Main Auditorium".to_string(),
      answers:  vec![
        Answer {
          question: "Question a".to_string(),
          kind:     "text".to_string(),
          answer:   Some("30 minutes".to_string()),
        },
        Answer {
          question: "Question b".to_string(),
          kind:     "yesno".to_string(),
          answer:   Some("Yes".to_string()),
        },
        Answer {
          question: "Question c".to_string(),
          kind:     "dropdown".to_string(),
          answer:   Some("8 ft, 10 ft".to_string()),
        },
        Answer {
          question: "Question d".to_string(),
          kind:     "section_header".to_string(),
          answer:   None,
        },
      ],
    });
  }
}
