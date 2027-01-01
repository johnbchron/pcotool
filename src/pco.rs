pub mod client;
pub mod snapshot;

use std::{collections::HashMap, sync::Arc};

use color_eyre::eyre::{Report, Result};
use futures::{StreamExt, TryStreamExt};

use self::client::{PcoClient, PcoObject};
pub use self::snapshot::{AnsweredRequest, EventSnapshot, RequestedResource};
use crate::DateTimeUtc;

pub const PCO_CONCURRENCY: usize = 5;

/// Fetches the events with instances between `start_date` and `end_date`.
#[tracing::instrument(skip(client))]
pub async fn find_relevant_events(
  client: Arc<PcoClient>,
  start_date: DateTimeUtc,
  end_date: DateTimeUtc,
) -> Result<Vec<EventSnapshot>> {
  let event_instances = client
    .fetch_all_event_instances_in_range(start_date, end_date)
    .await?
    .try_collect::<Vec<_>>()
    .await?;

  let mut instances_by_event: HashMap<String, Vec<PcoObject>> = HashMap::new();
  for instance in event_instances {
    if let Some(id) = instance.relationship_id("event") {
      instances_by_event.entry(id).or_default().push(instance);
    }
  }

  futures::stream::iter(instances_by_event)
    .map(|(id, instances)| {
      let client = client.clone();
      async move {
        let event = client.fetch_event(id).await?;
        let resources = fetch_requested_resources(&client, &event.id).await?;
        Ok(EventSnapshot::from_objects(&event, &instances, resources))
      }
    })
    .buffer_unordered(PCO_CONCURRENCY)
    .try_collect()
    .await
}

/// Fetches the resources requested for an event.
async fn fetch_requested_resources(
  client: &PcoClient,
  event_id: &str,
) -> Result<Vec<RequestedResource>> {
  let resource_requests = client
    .fetch_resource_requests_for_event(event_id.to_string())
    .await?;

  let resources = futures::stream::iter(resource_requests)
    .filter_map(|request| {
      let resource_id = request.relationship_id("resource");
      if resource_id.is_none() {
        tracing::warn!(
          "failed to find resource ID for resource request: {}",
          request.id
        );
      }
      futures::future::ready(resource_id.map(|id| (request, id)))
    })
    .map(|(request, resource_id)| async move {
      let resource = client.fetch_resource(resource_id).await?;
      Ok::<_, Report>(RequestedResource::from_objects(&request, &resource))
    })
    .buffer_unordered(PCO_CONCURRENCY)
    .try_collect::<Vec<_>>()
    .await?;

  Ok(resources.into_iter().flatten().collect())
}

/// Fetches the answers to the questions of each resource request.
pub async fn fetch_answers(
  client: &PcoClient,
  requests: &[&RequestedResource],
) -> Result<Vec<AnsweredRequest>> {
  futures::stream::iter(requests)
    .map(|request| async move {
      let answers = client
        .fetch_answers_for_resource_request(&request.request_id)
        .await?;
      Ok::<_, Report>(AnsweredRequest::from_objects(request, &answers))
    })
    .buffered(PCO_CONCURRENCY)
    .try_collect()
    .await
}
