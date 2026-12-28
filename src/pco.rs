pub mod client;
mod snapshot;

use std::{collections::HashMap, sync::Arc};

use color_eyre::eyre::Result;
use futures::{StreamExt, TryStreamExt};

use self::client::{PcoClient, PcoObject};
pub use self::snapshot::EventSnapshot;

pub const PCO_CONCURRENCY: usize = 5;

#[tracing::instrument(skip(client))]
pub async fn find_relevant_events(
  client: Arc<PcoClient>,
) -> Result<Vec<EventSnapshot>> {
  let start_date = chrono::Utc::now();
  let end_date = start_date + chrono::Duration::weeks(8);

  let event_instances = client
    .fetch_all_event_instances_in_range(start_date, end_date)
    .await?
    .try_collect::<Vec<_>>()
    .await?;

  let event_id_event_instance_map = Arc::new(
    event_instances
      .iter()
      .filter_map(|ei| Some((ei.relationship_id("event")?, ei.clone())))
      .fold(HashMap::new(), |mut map, (id, ei)| {
        map.entry(id).or_insert_with(Vec::new).push(ei);
        map
      }),
  );

  futures::stream::iter(event_id_event_instance_map.keys())
    // fetch the event for each event ID
    // ---
    // the client is cloned twice because we need it later, and the async
    // block needs to own the client, but the closure is FnMut so it
    // can't give away ownership.
    .then({
      let client = client.clone();
      move |id| {
        let client = client.clone();
        async move { client.fetch_event(id.to_string()).await }
      }
    })
    // fetch the resource requests for each event
    .map_ok({
      let event_id_event_instance_map = event_id_event_instance_map.clone();
      move |event| {
        let client = client.clone();
        let event_id_event_instance_map = event_id_event_instance_map.clone();
        async move {
          let resource_requests = client
            .fetch_resource_requests_for_event(event.id.clone())
            .await?;
          // fetch the resources for each resource request
          let resources = futures::stream::iter(resource_requests)
            .map(|rr| {
              let resource_id = rr.relationship_id("resource");
              if resource_id.is_none() {
                tracing::warn!(
                  "failed to find resource ID for resource request: {}",
                  rr.id
                );
              }
              resource_id
            })
            .filter_map(futures::future::ready)
            .map(move |id| {
              let client = client.clone();
              async move { client.fetch_resource(id).await }
            })
            .buffer_unordered(PCO_CONCURRENCY)
            .try_collect::<Vec<PcoObject>>()
            .await?;
          let instances = event_id_event_instance_map
            .get(&event.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
          Ok(EventSnapshot::from_objects(&event, instances, &resources))
        }
      }
    })
    .try_buffer_unordered(PCO_CONCURRENCY)
    .try_collect()
    .await
}
