use std::{collections::HashMap, sync::Arc, time::Duration};

use chrono::SecondsFormat;
use color_eyre::{
  Section, SectionExt,
  eyre::{OptionExt, Report, Result, WrapErr, eyre},
};
use futures::Stream;
use reqwest::{Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Semaphore, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tracing::instrument;

use super::PCO_CONCURRENCY;
use crate::{DateTimeUtc, secrets::Secrets};

const URL_PREFIX: &str = "https://api.planningcenteronline.com/calendar/v2";
/// The Calendar API version to use. Without one, PCO uses the version the
/// app was registered with.
const API_VERSION: &str = "2026-06-22";
/// The largest page size PCO allows.
const PAGE_SIZE: usize = 100;
/// How many times to try a request before giving up.
const MAX_ATTEMPTS: u32 = 6;

/// A failed attempt at a request.
struct Failure {
  retryable:    bool,
  /// PCO refused the request because of rate limits, which is expected
  /// during a sweep.
  rate_limited: bool,
  error:        Report,
  retry_after:  Option<Duration>,
}

pub struct PcoClient {
  client:           reqwest::Client,
  secrets:          Secrets,
  semaphore:        Arc<Semaphore>,
  cached_resources: Arc<Mutex<HashMap<String, PcoObject>>>,
}

impl PcoClient {
  pub fn new(secrets: Secrets) -> Self {
    Self {
      client: reqwest::Client::new(),
      secrets,
      semaphore: Arc::new(Semaphore::new(PCO_CONCURRENCY)),
      cached_resources: Arc::new(Mutex::new(HashMap::new())),
    }
  }

  /// Fetches a URL, retrying rate limits, server errors and network errors.
  /// Every PCO request is a `GET`, so retrying is always safe.
  async fn fetch(&self, url: &str) -> Result<PcoResponse> {
    let mut attempt = 0;
    loop {
      attempt += 1;
      let failure = match self.attempt(url).await {
        Ok(response) => return Ok(response),
        Err(failure) => failure,
      };
      if !failure.retryable {
        return Err(failure.error);
      }
      if attempt >= MAX_ATTEMPTS {
        return Err(
          failure
            .error
            .wrap_err(format!("giving up after {attempt} attempts")),
        );
      }

      let delay = failure.retry_after.unwrap_or_else(|| backoff(attempt));
      if failure.rate_limited {
        tracing::debug!(attempt, ?delay, "pco rate limit hit, retrying");
      } else {
        tracing::warn!(
          attempt,
          ?delay,
          "pco request failed, retrying: {}",
          failure.error
        );
      }
      tokio::time::sleep(delay).await;
    }
  }

  /// Fetches a URL once. The concurrency permit is held only while the
  /// request is in flight, not while waiting to retry.
  async fn attempt(&self, url: &str) -> Result<PcoResponse, Failure> {
    let permit = self.semaphore.acquire().await.map_err(|e| Failure {
      retryable:    false,
      rate_limited: false,
      error:        Report::new(e).wrap_err("failed to acquire semaphore"),
      retry_after:  None,
    })?;
    tracing::debug!(url, "fetching");
    let resp = self
      .client
      .get(url)
      .basic_auth(&self.secrets.pco_app_id, Some(&self.secrets.pco_secret))
      .header("X-PCO-API-Version", API_VERSION)
      .send()
      .await
      .map_err(|e| Failure {
        retryable:    true,
        rate_limited: false,
        error:        Report::new(e).wrap_err("failed to fetch from pco"),
        retry_after:  None,
      })?;
    let status = resp.status();
    let retry_after = retry_after(&resp);
    let text = resp.text().await.map_err(|e| Failure {
      retryable:    true,
      rate_limited: false,
      error:        Report::new(e)
        .wrap_err("failed to decode pco response as utf-8 plaintext"),
      retry_after:  None,
    })?;
    drop(permit);

    let parsed = serde_json::from_str::<PcoResponse>(&text);
    if !status.is_success() {
      let error = match parsed {
        Ok(PcoResponse::Error { errors }) => error_from_pco_errors(errors),
        _ => eyre!("pco error").section(text.header("Original Response:")),
      };
      return Err(Failure {
        retryable: is_retryable(status),
        rate_limited: status == StatusCode::TOO_MANY_REQUESTS,
        error: error.wrap_err(format!("pco request failed: HTTP {status}")),
        retry_after,
      });
    }

    parsed
      .wrap_err("failed to parse pco json response")
      .with_section(|| text.header("Original Response:"))
      .map_err(|error| Failure {
        retryable: false,
        rate_limited: false,
        error,
        retry_after: None,
      })
  }

  /// Fetches every page of a list endpoint, following `links.next`.
  async fn fetch_all(&self, path: &str) -> Result<Vec<PcoObject>> {
    let mut results = Vec::new();
    let mut next = Some(format!("{URL_PREFIX}{path}?per_page={PAGE_SIZE}"));
    while let Some(url) = next {
      match self.fetch(&url).await? {
        PcoResponse::Multiple { data, links, .. } => {
          results.extend(data);
          next = links.get("next").cloned();
        }
        PcoResponse::Single { .. } => {
          return Err(eyre!("unexpected single-item response"));
        }
        PcoResponse::Error { errors } => {
          return Err(error_from_pco_errors(errors));
        }
      }
    }
    Ok(results)
  }

  #[instrument(skip(self))]
  pub async fn fetch_event(&self, id: String) -> Result<PcoObject> {
    let url = format!("{URL_PREFIX}/events/{id}");
    self.fetch(&url).await.and_then(|r| r.into_single())
  }

  #[instrument(skip(self))]
  pub async fn fetch_resource_requests_for_event(
    &self,
    event_id: String,
  ) -> Result<Vec<PcoObject>> {
    self
      .fetch_all(&format!("/events/{event_id}/event_resource_requests"))
      .await
  }

  #[instrument(skip(self))]
  pub async fn fetch_answers_for_resource_request(
    &self,
    request_id: &str,
  ) -> Result<Vec<PcoObject>> {
    self
      .fetch_all(&format!("/event_resource_requests/{request_id}/answers"))
      .await
  }

  #[instrument(skip(self))]
  pub async fn fetch_resource(&self, resource_id: String) -> Result<PcoObject> {
    let cached = self.cached_resources.lock().await;
    if let Some(resource) = cached.get(&resource_id) {
      return Ok(resource.clone());
    }
    drop(cached);

    let url = format!("{URL_PREFIX}/resources/{resource_id}");
    let resource = self.fetch(&url).await.and_then(|r| r.into_single())?;
    self
      .cached_resources
      .lock()
      .await
      .insert(resource_id, resource.clone());

    Ok(resource)
  }

  #[instrument(
    skip(self),
    fields(
      start = start.to_rfc3339_opts(SecondsFormat::Secs, false),
      end = end.to_rfc3339_opts(SecondsFormat::Secs, false)
    )
  )]
  async fn fetch_event_instances_in_range(
    &self,
    start: DateTimeUtc,
    end: DateTimeUtc,
    offset: Option<usize>,
  ) -> Result<PcoResponse> {
    let url = format!(
      "{URL_PREFIX}/event_instances?where[starts_at][gte]={}&\
       where[starts_at][lt]={}&offset={}",
      start.to_rfc3339_opts(SecondsFormat::Secs, true),
      end.to_rfc3339_opts(SecondsFormat::Secs, true),
      offset.unwrap_or(0),
    );
    self.fetch(&url).await
  }

  #[instrument(skip(self))]
  pub async fn fetch_all_event_instances_in_range(
    self: &Arc<Self>,
    start: DateTimeUtc,
    end: DateTimeUtc,
  ) -> Result<impl Stream<Item = Result<PcoObject>>> {
    let (tx, rx) = mpsc::channel(100);

    let initial_response = self
      .fetch_event_instances_in_range(start, end, None)
      .await?;

    let total_count = match initial_response {
      PcoResponse::Multiple { meta, .. } => meta
        .get("total_count")
        .ok_or_eyre("missing total count")?
        .as_u64()
        .ok_or_eyre("total count is not a number")?,
      PcoResponse::Single { .. } => {
        return Err(eyre!("unexpected single-item response"));
      }
      PcoResponse::Error { errors } => {
        return Err(error_from_pco_errors(errors));
      }
    };

    let client = Arc::clone(self);

    for offset in (0..total_count).step_by(25) {
      let client = client.clone();
      let tx = tx.clone();

      tokio::spawn(async move {
        let response = client
          .fetch_event_instances_in_range(start, end, Some(offset as usize))
          .await
          .and_then(|r| r.into_data_vec());

        match response {
          Ok(data) => {
            for item in data {
              tx.send(Ok(item)).await.unwrap();
            }
          }
          Err(e) => {
            tx.send(Err(e)).await.unwrap();
          }
        }
      });
    }

    // Drop the original sender to close the channel once all tasks are complete
    drop(tx);

    Ok(ReceiverStream::new(rx))
  }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PcoError {
  code:   String,
  title:  String,
  detail: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PcoResponse {
  Single {
    data: PcoObject,
  },
  Multiple {
    data:     Vec<PcoObject>,
    #[serde(default)]
    included: Vec<PcoObject>,
    #[serde(default)]
    links:    HashMap<String, String>,
    #[serde(default)]
    meta:     HashMap<String, serde_json::Value>,
  },
  Error {
    errors: Vec<PcoError>,
  },
}

/// Whether a request that failed with `status` is worth retrying.
fn is_retryable(status: StatusCode) -> bool {
  status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

/// The delay before retrying after `attempt` failed attempts: 2, 4, 8...
/// seconds.
fn backoff(attempt: u32) -> Duration { Duration::from_secs(1 << attempt) }

/// How long PCO asked us to wait before retrying, if it said.
fn retry_after(resp: &Response) -> Option<Duration> {
  resp
    .headers()
    .get(reqwest::header::RETRY_AFTER)
    .and_then(|v| v.to_str().ok())
    .and_then(|v| v.parse::<u64>().ok())
    .map(Duration::from_secs)
}

/// Builds a report from the errors in a PCO error response.
fn error_from_pco_errors(errors: Vec<PcoError>) -> Report {
  let mut error = eyre!("pco error");
  for err in errors {
    error = error.section(format!("{err:#?}"));
  }
  error
}

impl PcoResponse {
  pub fn into_data_vec(self) -> Result<Vec<PcoObject>> {
    match self {
      PcoResponse::Single { data } => Ok(vec![data]),
      PcoResponse::Multiple { data, .. } => Ok(data),
      PcoResponse::Error { errors } => Err(error_from_pco_errors(errors)),
    }
  }

  pub fn into_single(self) -> Result<PcoObject> {
    match self {
      PcoResponse::Single { data } => Ok(data),
      PcoResponse::Multiple { .. } => {
        Err(eyre!("unexpected multi-item response"))
      }
      PcoResponse::Error { errors } => Err(error_from_pco_errors(errors)),
    }
  }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PcoObject {
  #[serde(rename = "type")]
  pub type_:         String,
  pub id:            String,
  #[serde(default)]
  pub attributes:    Option<HashMap<String, serde_json::Value>>,
  #[serde(default)]
  pub relationships: Option<HashMap<String, serde_json::Value>>,
  #[serde(default)]
  pub links:         Option<HashMap<String, Option<String>>>,
}

impl PcoObject {
  /// Gets a string attribute.
  pub fn get_attribute(&self, key: &str) -> Option<String> {
    Some(self.attributes.as_ref()?.get(key)?.as_str()?.to_string())
  }

  /// Gets the ID of a to-one relationship, i.e.
  /// `relationships.<name>.data.id`.
  pub fn relationship_id(&self, name: &str) -> Option<String> {
    let id = self
      .relationships
      .as_ref()?
      .get(name)?
      .get("data")?
      .get("id")?;
    Some(id.as_str()?.to_string())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn object(json: serde_json::Value) -> PcoObject {
    serde_json::from_value(json).unwrap()
  }

  #[test]
  fn relationship_id_reads_to_one_relationship() {
    let instance = object(serde_json::json!({
      "type": "EventInstance",
      "id": "1",
      "relationships": {
        "event": { "data": { "type": "Event", "id": "42" } },
      },
    }));

    assert_eq!(instance.relationship_id("event").as_deref(), Some("42"));
    assert_eq!(instance.relationship_id("resource"), None);
  }

  #[test]
  fn relationship_id_handles_missing_or_empty_relationships() {
    let bare = object(serde_json::json!({ "type": "Event", "id": "1" }));
    let empty = object(serde_json::json!({
      "type": "Event",
      "id": "1",
      "relationships": { "owner": { "data": null } },
    }));

    assert_eq!(bare.relationship_id("owner"), None);
    assert_eq!(empty.relationship_id("owner"), None);
  }

  #[test]
  fn retries_rate_limits_and_server_errors_only() {
    assert!(is_retryable(StatusCode::TOO_MANY_REQUESTS));
    assert!(is_retryable(StatusCode::BAD_GATEWAY));
    assert!(!is_retryable(StatusCode::NOT_FOUND));
    assert!(!is_retryable(StatusCode::UNAUTHORIZED));
  }

  #[test]
  fn backoff_doubles() {
    assert_eq!(backoff(1), Duration::from_secs(2));
    assert_eq!(backoff(5), Duration::from_secs(32));
  }
}
