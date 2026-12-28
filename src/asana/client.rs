use std::time::Duration;

use chrono::NaiveDate;
use color_eyre::{
  Section, SectionExt,
  eyre::{Report, Result, WrapErr, eyre},
};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, de::DeserializeOwned};
use tracing::instrument;

use super::{AsanaTag, AsanaTask, TagSet};
use crate::secrets::Secrets;

const API_URL: &str = "https://app.asana.com/api/1.0";
const TASK_OPT_FIELDS: &str = "name,html_notes,tags,tags.name";
/// The largest page size Asana allows.
const PAGE_SIZE: &str = "100";

/// An error in an Asana error response.
#[derive(Clone, Debug, Deserialize)]
#[allow(dead_code, reason = "help and phrase are only read through Debug")]
struct AsanaError {
  message: String,
  help:    Option<String>,
  phrase:  Option<String>,
}

/// The body of an Asana error response.
#[derive(Debug, Deserialize)]
struct ErrorBody {
  errors: Vec<AsanaError>,
}

/// The cursor for the next page of a list response.
#[derive(Debug, Deserialize)]
struct NextPage {
  offset: String,
}

/// The body of a successful Asana response.
#[derive(Debug, Deserialize)]
struct Body<T> {
  data:      T,
  #[serde(default)]
  next_page: Option<NextPage>,
}

/// A client for the Asana API.
///
/// It knows the API, not the sync: callers decide what to create and change.
pub struct AsanaClient {
  client:    reqwest::Client,
  secrets:   Secrets,
  semaphore: tokio::sync::Semaphore,
}

impl AsanaClient {
  /// Create a new Asana client.
  pub fn new(secrets: Secrets) -> Self {
    Self {
      client: reqwest::Client::new(),
      secrets,
      semaphore: tokio::sync::Semaphore::new(10),
    }
  }

  /// Starts an authenticated request to an API path.
  fn request(&self, method: Method, path: &str) -> RequestBuilder {
    self
      .client
      .request(method, format!("{API_URL}{path}"))
      .bearer_auth(&self.secrets.asana_pat)
  }

  /// Sends a request and decodes a successful response.
  async fn send<T: DeserializeOwned>(
    &self,
    req: RequestBuilder,
  ) -> Result<Body<T>> {
    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    let resp = req.send().await.wrap_err("failed to send request")?;
    drop(permit);

    decode(resp).await
  }

  /// Fetches every page of a list endpoint.
  async fn get_all<T: DeserializeOwned>(
    &self,
    path: &str,
    query: &[(&str, &str)],
  ) -> Result<Vec<T>> {
    let mut results = Vec::new();
    let mut offset: Option<String> = None;

    loop {
      let mut req = self
        .request(Method::GET, path)
        .query(query)
        .query(&[("limit", PAGE_SIZE)]);
      if let Some(offset) = &offset {
        req = req.query(&[("offset", offset)]);
      }

      let body: Body<Vec<T>> = self.send(req).await?;
      results.extend(body.data);
      match body.next_page {
        Some(next_page) => offset = Some(next_page.offset),
        None => break,
      }
    }

    Ok(results)
  }

  /// Fetch every task in the project.
  #[instrument(skip(self))]
  pub async fn get_all_tasks(&self) -> Result<Vec<AsanaTask>> {
    let path = format!("/projects/{}/tasks", self.secrets.asana_project_gid);
    self
      .get_all(&path, &[("opt_fields", TASK_OPT_FIELDS)])
      .await
  }

  /// Fetch every tag in the workspace.
  #[instrument(skip(self))]
  pub async fn get_all_tags(&self) -> Result<TagSet> {
    let workspace = self.secrets.asana_workspace_gid.to_string();
    let tags: Vec<AsanaTag> =
      self.get_all("/tags", &[("workspace", &workspace)]).await?;
    Ok(TagSet::new(tags))
  }

  /// Create a task in the project. Subtasks are added separately.
  #[instrument(skip(self, html_notes, tag_gids), fields(task_gid))]
  pub async fn create_task(
    &self,
    name: &str,
    html_notes: &str,
    due_on: NaiveDate,
    tag_gids: &[&str],
  ) -> Result<AsanaTask> {
    let payload = serde_json::json!({
      "data": {
        "html_notes": html_notes,
        "name": name,
        "projects": [
          self.secrets.asana_project_gid.to_string()
        ],
        "tags": tag_gids,
        "due_on": due_on.to_string(),
      },
    });
    let req = self
      .request(Method::POST, "/tasks")
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .json(&payload);

    let task: AsanaTask = self.send(req).await?.data;
    tracing::Span::current().record("task_gid", &task.gid);
    tracing::info!("created task");

    Ok(task)
  }

  /// Update a task's notes, and optionally its name and due date.
  #[instrument(skip(self, html_notes))]
  pub async fn update_task(
    &self,
    task_gid: &str,
    html_notes: &str,
    name: Option<&str>,
    due_on: Option<NaiveDate>,
  ) -> Result<AsanaTask> {
    let mut payload = serde_json::json!({
      "data": {
        "html_notes": html_notes,
      },
    });
    if let Some(name) = name {
      payload["data"]["name"] = serde_json::json!(name);
    }
    if let Some(due_on) = due_on {
      payload["data"]["due_on"] = serde_json::json!(due_on.to_string());
    }
    let req = self
      .request(Method::PUT, &format!("/tasks/{task_gid}"))
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .json(&payload);

    let task: AsanaTask = self.send(req).await?.data;
    tracing::info!("updated task");

    Ok(task)
  }

  /// Remove a tag from a task.
  pub async fn remove_tag_from_task(
    &self,
    task_gid: &str,
    tag_gid: &str,
  ) -> Result<()> {
    self.change_tag(task_gid, "removeTag", tag_gid).await
  }

  /// Add a tag to a task.
  pub async fn add_tag_to_task(
    &self,
    task_gid: &str,
    tag_gid: &str,
  ) -> Result<()> {
    self.change_tag(task_gid, "addTag", tag_gid).await
  }

  async fn change_tag(
    &self,
    task_gid: &str,
    action: &str,
    tag_gid: &str,
  ) -> Result<()> {
    let payload = serde_json::json!({ "data": { "tag": tag_gid } });
    let req = self
      .request(Method::POST, &format!("/tasks/{task_gid}/{action}"))
      .json(&payload);

    let _: Body<serde::de::IgnoredAny> = self.send(req).await?;
    Ok(())
  }

  /// List the subtasks of a task.
  pub async fn list_subtasks(
    &self,
    parent_task_gid: &str,
  ) -> Result<Vec<AsanaTask>> {
    self
      .get_all(&format!("/tasks/{parent_task_gid}/subtasks"), &[(
        "opt_fields",
        TASK_OPT_FIELDS,
      )])
      .await
      .wrap_err("failed to list subtasks")
  }

  /// Create a subtask, retrying transient failures (5xx, 429, transport
  /// errors) with exponential backoff.
  ///
  /// Subtask creation is not idempotent: a request that times out may still
  /// have succeeded server-side. Before each retry we check whether a subtask
  /// with this name already exists and return it instead of creating a
  /// duplicate.
  #[instrument(skip(self), fields(task_gid))]
  pub async fn create_subtask(
    &self,
    parent_task_gid: &str,
    name: &str,
  ) -> Result<AsanaTask> {
    const MAX_ATTEMPTS: u32 = 5;

    let mut attempt = 0;
    loop {
      attempt += 1;
      let (error, retry_after) =
        match self.try_create_subtask(parent_task_gid, name).await? {
          SubtaskAttempt::Created(task) => {
            tracing::Span::current().record("task_gid", &task.gid);
            tracing::info!("created subtask");
            return Ok(task);
          }
          SubtaskAttempt::Retryable { error, retry_after } => {
            if attempt >= MAX_ATTEMPTS {
              return Err(error.wrap_err(format!(
                "giving up on subtask after {attempt} attempts"
              )));
            }
            (error, retry_after)
          }
        };

      let delay =
        retry_after.unwrap_or_else(|| Duration::from_secs(1 << attempt));
      tracing::warn!(
        attempt,
        ?delay,
        "transient error creating subtask, retrying: {error}"
      );
      tokio::time::sleep(delay).await;

      // the failed request may have gone through anyway
      if let Some(existing) = self
        .list_subtasks(parent_task_gid)
        .await?
        .into_iter()
        .find(|t| t.name == name)
      {
        tracing::Span::current().record("task_gid", &existing.gid);
        tracing::info!("subtask already exists after failed request");
        return Ok(existing);
      }
    }
  }

  async fn try_create_subtask(
    &self,
    parent_task_gid: &str,
    name: &str,
  ) -> Result<SubtaskAttempt> {
    let payload = serde_json::json!({ "data": { "name": name } });
    let req = self
      .request(Method::POST, &format!("/tasks/{parent_task_gid}/subtasks"))
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .json(&payload);

    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    let resp = match req.send().await {
      Ok(resp) => resp,
      Err(e) => {
        return Ok(SubtaskAttempt::Retryable {
          error:       Report::new(e).wrap_err("failed to send request"),
          retry_after: None,
        });
      }
    };
    drop(permit);

    let status = resp.status();
    let retry_after = retry_after(&resp);
    let retryable =
      status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;

    match decode::<AsanaTask>(resp).await {
      Ok(body) => Ok(SubtaskAttempt::Created(body.data)),
      Err(error) if retryable => {
        Ok(SubtaskAttempt::Retryable { error, retry_after })
      }
      Err(error) => Err(error),
    }
  }
}

/// The outcome of a single subtask creation attempt.
enum SubtaskAttempt {
  Created(AsanaTask),
  Retryable {
    error:       Report,
    retry_after: Option<Duration>,
  },
}

/// Checks a response's status and decodes its body.
async fn decode<T: DeserializeOwned>(resp: Response) -> Result<Body<T>> {
  let status = resp.status();
  let text = resp
    .text()
    .await
    .wrap_err("failed to decode response as utf-8 plaintext")?;

  if !status.is_success() {
    return Err(error_from_response(status, &text));
  }

  serde_json::from_str(&text)
    .wrap_err("failed to parse response")
    .with_section(|| text.header("Original Response:"))
}

/// Builds a report for an unsuccessful response.
fn error_from_response(status: StatusCode, text: &str) -> Report {
  match serde_json::from_str::<ErrorBody>(text) {
    Ok(body) => {
      let messages: Vec<_> =
        body.errors.iter().map(|e| e.message.as_str()).collect();
      let error = eyre!("asana error: HTTP {status}: {}", messages.join("; "));
      body
        .errors
        .into_iter()
        .fold(error, |error, err| error.section(format!("{err:#?}")))
    }
    Err(_) => eyre!("asana error: HTTP {status}")
      .with_section(|| text.to_string().header("Original Response:")),
  }
}

/// The delay a response asks for before retrying, if any.
fn retry_after(resp: &Response) -> Option<Duration> {
  resp
    .headers()
    .get(reqwest::header::RETRY_AFTER)
    .and_then(|v| v.to_str().ok())
    .and_then(|v| v.parse::<u64>().ok())
    .map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn error_report_includes_status_and_asana_errors() {
    let report = error_from_response(
      StatusCode::BAD_REQUEST,
      r#"{"errors":[{"message":"tag: Not a recognized ID: 123"},{"message":"x"}]}"#,
    );

    assert_eq!(
      report.to_string(),
      "asana error: HTTP 400 Bad Request: tag: Not a recognized ID: 123; x"
    );
  }

  #[test]
  fn error_report_for_unparseable_body() {
    let report =
      error_from_response(StatusCode::BAD_GATEWAY, "<html>bad gateway</html>");

    assert_eq!(report.to_string(), "asana error: HTTP 502 Bad Gateway");
  }
}
