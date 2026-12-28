pub mod state;
mod tags;

use std::fmt::Debug;

use chrono::NaiveDate;
use color_eyre::{
  Section, SectionExt,
  eyre::{Report, Result, WrapErr, eyre},
};
use reqwest::Response;
use serde::{Deserialize, Serialize};
use tracing::instrument;

pub use self::{
  state::{StateError, StoredState, render_notes, replace_state},
  tags::{MetaTags, TagSet},
};
use crate::{model::CanonTask, secrets::Secrets};

const TASK_OPT_FIELDS: &str = "name,html_notes,tags,tags.name";

/// The error type returned by the Asana API.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AsanaError {
  pub message: String,
  pub help:    Option<String>,
  pub phrase:  Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AsanaNextPage {
  pub offset: String,
  pub path:   String,
  pub uri:    String,
}

/// A generic wrapper type around Asana responses.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum AsanaResponse<T>
where
  T: Debug,
{
  Success {
    data:      T,
    next_page: Option<AsanaNextPage>,
  },
  Error {
    errors: Vec<AsanaError>,
  },
}

fn error_from_asana_errors(errors: Vec<AsanaError>) -> Report {
  let mut error = eyre!("asana error");
  for err in errors {
    error = error.section(format!("{err:#?}"));
  }
  error
}

impl<T> AsanaResponse<T>
where
  T: Debug + for<'a> serde::Deserialize<'a>,
{
  /// Convert the response into a [`color_eyre`] result.
  pub fn into_result(self) -> Result<T> {
    match self {
      AsanaResponse::Success { data, .. } => Ok(data),
      AsanaResponse::Error { errors } => Err(error_from_asana_errors(errors)),
    }
  }

  /// Decode a response as an Asana response.
  pub async fn decode_response(input: Response) -> Result<Self> {
    let text_resp = input
      .text()
      .await
      .wrap_err("failed to decode response as utf-8 plaintext")?;
    let resp = serde_json::from_str::<AsanaResponse<T>>(&text_resp)
      .wrap_err("failed to parse response")
      .with_section(|| text_resp.header("Original Response:"))?;
    Ok(resp)
  }
}

/// A client for interacting with the Asana API.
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

  async fn send_request<T>(
    &self,
    req: reqwest::RequestBuilder,
  ) -> Result<AsanaResponse<T>>
  where
    T: Debug + for<'a> serde::Deserialize<'a>,
  {
    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    let resp = req.send().await.wrap_err("failed to fetch")?;
    drop(permit);

    AsanaResponse::decode_response(resp).await
  }

  /// Fetch tasks in the PCOTool project from the Asana API.
  #[instrument(skip(self))]
  async fn get_tasks(
    &self,
    offset: Option<&str>,
  ) -> Result<AsanaResponse<Vec<AsanaTask>>> {
    let url = format!(
      "https://app.asana.com/api/1.0/projects/{project_gid}/tasks",
      project_gid = self.secrets.asana_project_gid
    );

    let mut req = self
      .client
      .get(&url)
      .bearer_auth(&self.secrets.asana_pat)
      .query(&[("opt_fields", TASK_OPT_FIELDS), ("limit", "25")]);
    if let Some(offset) = offset {
      req = req.query(&[("offset", offset)])
    }

    self.send_request(req).await
  }

  /// Fetch all tasks in the PCOTool project from the Asana API.
  #[instrument(skip(self))]
  pub async fn get_all_tasks(&self) -> Result<Vec<AsanaTask>> {
    let mut resp = self.get_tasks(None).await?;
    let mut results: Vec<AsanaTask> = vec![];

    loop {
      let (mut data, next_page) = match resp {
        AsanaResponse::Success { data, next_page } => (data, next_page),
        AsanaResponse::Error { errors } => {
          return Err(error_from_asana_errors(errors));
        }
      };

      results.append(&mut data);
      let Some(next_page) = next_page else {
        break;
      };

      resp = self.get_tasks(Some(&next_page.offset)).await?;
    }

    Ok(results)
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
    let url = "https://app.asana.com/api/1.0/tasks";

    let request_payload = serde_json::json!({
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
      .client
      .post(url)
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .bearer_auth(&self.secrets.asana_pat)
      .json(&request_payload);

    let task: AsanaTask = self.send_request(req).await?.into_result()?;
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
    let url = format!("https://app.asana.com/api/1.0/tasks/{task_gid}");

    let mut request_payload = serde_json::json!({
      "data": {
        "html_notes": html_notes,
      },
    });
    if let Some(name) = name {
      request_payload["data"]["name"] = serde_json::json!(name);
    }
    if let Some(due_on) = due_on {
      request_payload["data"]["due_on"] = serde_json::json!(due_on.to_string());
    }

    let req = self
      .client
      .put(url)
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .bearer_auth(&self.secrets.asana_pat)
      .json(&request_payload);

    let task: AsanaTask = self.send_request(req).await?.into_result()?;
    tracing::info!("updated task");

    Ok(task)
  }

  pub async fn remove_tag_from_task(
    &self,
    task_gid: &str,
    tag_gid: &str,
  ) -> Result<()> {
    let url =
      format!("https://app.asana.com/api/1.0/tasks/{task_gid}/removeTag");

    let request_payload = serde_json::json!({
      "data": {
        "tag": tag_gid,
      },
    });

    let req = self
      .client
      .post(url)
      .bearer_auth(&self.secrets.asana_pat)
      .json(&request_payload);

    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    let _resp = req.send().await.wrap_err("failed to fetch")?;
    drop(permit);

    Ok(())
  }

  pub async fn add_tag_to_task(
    &self,
    task_gid: &str,
    tag_gid: &str,
  ) -> Result<()> {
    let url = format!("https://app.asana.com/api/1.0/tasks/{task_gid}/addTag");

    let request_payload = serde_json::json!({
      "data": {
        "tag": tag_gid,
      },
    });

    let req = self
      .client
      .post(url)
      .bearer_auth(&self.secrets.asana_pat)
      .json(&request_payload);

    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    req.send().await.wrap_err("failed to fetch")?;
    drop(permit);

    Ok(())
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

      let delay = retry_after
        .unwrap_or_else(|| std::time::Duration::from_secs(1 << attempt));
      tracing::warn!(
        attempt,
        ?delay,
        "transient error creating subtask, retrying: {error}"
      );
      tokio::time::sleep(delay).await;

      // the failed request may have gone through anyway
      if let Some(existing) =
        self.find_subtask_by_name(parent_task_gid, name).await?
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
    let url = format!(
      "https://app.asana.com/api/1.0/tasks/{parent_task_gid}/subtasks",
    );

    let request_payload = serde_json::json!({
      "data": {
        "name": name,
      },
    });

    let req = self
      .client
      .post(url)
      .query(&[("opt_fields", TASK_OPT_FIELDS)])
      .bearer_auth(&self.secrets.asana_pat)
      .json(&request_payload);

    let permit = self
      .semaphore
      .acquire()
      .await
      .wrap_err("failed to acquire semaphore")?;
    let resp = match req.send().await {
      Ok(resp) => resp,
      Err(e) => {
        return Ok(SubtaskAttempt::Retryable {
          error:       Report::new(e).wrap_err("failed to fetch"),
          retry_after: None,
        });
      }
    };
    drop(permit);

    let status = resp.status();
    let retry_after = resp
      .headers()
      .get(reqwest::header::RETRY_AFTER)
      .and_then(|v| v.to_str().ok())
      .and_then(|v| v.parse::<u64>().ok())
      .map(std::time::Duration::from_secs);
    let retryable = status.is_server_error()
      || status == reqwest::StatusCode::TOO_MANY_REQUESTS;

    match AsanaResponse::<AsanaTask>::decode_response(resp)
      .await
      .and_then(AsanaResponse::into_result)
    {
      Ok(task) => Ok(SubtaskAttempt::Created(task)),
      Err(error) if retryable => Ok(SubtaskAttempt::Retryable {
        error: error.wrap_err(format!("HTTP {status}")),
        retry_after,
      }),
      Err(error) => Err(error.wrap_err(format!("HTTP {status}"))),
    }
  }

  /// Find an existing subtask of `parent_task_gid` with the given name.
  async fn find_subtask_by_name(
    &self,
    parent_task_gid: &str,
    name: &str,
  ) -> Result<Option<AsanaTask>> {
    let subtasks = self.list_subtasks(parent_task_gid).await?;
    Ok(subtasks.into_iter().find(|t| t.name == name))
  }

  /// List the subtasks of a task (the first 100).
  pub async fn list_subtasks(
    &self,
    parent_task_gid: &str,
  ) -> Result<Vec<AsanaTask>> {
    let url = format!(
      "https://app.asana.com/api/1.0/tasks/{parent_task_gid}/subtasks",
    );

    let req = self
      .client
      .get(url)
      .bearer_auth(&self.secrets.asana_pat)
      .query(&[("opt_fields", TASK_OPT_FIELDS), ("limit", "100")]);

    let subtasks: Vec<AsanaTask> = self
      .send_request(req)
      .await?
      .into_result()
      .wrap_err("failed to list subtasks")?;

    Ok(subtasks)
  }

  /// Fetch tags from the Asana API.
  #[instrument(skip(self))]
  async fn get_tags(
    &self,
    offset: Option<&str>,
  ) -> Result<AsanaResponse<Vec<AsanaTag>>> {
    let url = "https://app.asana.com/api/1.0/tags";

    let mut req = self
      .client
      .get(url)
      .bearer_auth(&self.secrets.asana_pat)
      .query(&[
        ("limit", "100"),
        ("workspace", &self.secrets.asana_workspace_gid.to_string()),
      ]);
    if let Some(offset) = offset {
      req = req.query(&[("offset", offset)])
    }

    self.send_request(req).await
  }

  /// Fetch every tag in the workspace.
  #[instrument(skip(self))]
  pub async fn get_all_tags(&self) -> Result<TagSet> {
    let mut resp = self.get_tags(None).await?;
    let mut results: Vec<AsanaTag> = vec![];

    loop {
      let (mut data, next_page) = match resp {
        AsanaResponse::Success { data, next_page } => (data, next_page),
        AsanaResponse::Error { errors } => {
          return Err(error_from_asana_errors(errors));
        }
      };

      results.append(&mut data);
      let Some(next_page) = next_page else {
        break;
      };

      resp = self.get_tags(Some(&next_page.offset)).await?;
    }

    Ok(TagSet::new(results))
  }
}

/// The outcome of a single subtask creation attempt.
enum SubtaskAttempt {
  Created(AsanaTask),
  Retryable {
    error:       Report,
    retry_after: Option<std::time::Duration>,
  },
}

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
