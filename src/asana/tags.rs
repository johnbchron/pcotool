use std::collections::HashMap;

use color_eyre::eyre::{OptionExt, Result};

use super::AsanaTag;
use crate::rules;

/// All tags in the workspace, fetched once per run.
#[derive(Clone, Debug)]
pub struct TagSet {
  /// Tags sorted by GID, so that lookups by name are deterministic when
  /// names collide.
  tags: Vec<AsanaTag>,
}

impl TagSet {
  /// Builds a tag set, dropping duplicate GIDs.
  pub fn new(tags: impl IntoIterator<Item = AsanaTag>) -> Self {
    let by_gid: HashMap<_, _> =
      tags.into_iter().map(|t| (t.gid.clone(), t)).collect();
    let mut tags: Vec<_> = by_gid.into_values().collect();
    tags.sort_by(|a, b| a.gid.cmp(&b.gid));
    Self { tags }
  }

  /// Finds a tag by name. If several tags share the name, the one with the
  /// lowest GID wins.
  pub fn by_name(&self, name: &str) -> Option<&AsanaTag> {
    self.tags.iter().find(|t| t.name == name)
  }

  /// Finds a tag by name, or fails if there is none.
  pub fn require(&self, name: &str) -> Result<AsanaTag> {
    self
      .by_name(name)
      .cloned()
      .ok_or_eyre(format!("failed to find \"{name}\" tag"))
  }
}

/// The tags the sync uses to flag what happened to a task.
#[derive(Clone, Debug)]
pub struct MetaTags {
  pub new:               AsanaTag,
  pub updated_name:      AsanaTag,
  pub updated_resources: AsanaTag,
  pub updated_due_date:  AsanaTag,
}

impl MetaTags {
  /// Looks up every meta tag, failing if any is missing.
  pub fn resolve(tags: &TagSet) -> Result<Self> {
    Ok(Self {
      new:               tags.require(rules::NEW_TAG)?,
      updated_name:      tags.require(rules::UPDATED_NAME_TAG)?,
      updated_resources: tags.require(rules::UPDATED_RESOURCES_TAG)?,
      updated_due_date:  tags.require(rules::UPDATED_DUE_DATE_TAG)?,
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn tag(gid: &str, name: &str) -> AsanaTag {
    AsanaTag {
      gid:  gid.to_string(),
      name: name.to_string(),
    }
  }

  #[test]
  fn by_name_prefers_lowest_gid() {
    let tags = TagSet::new([tag("3", "KA"), tag("1", "KA"), tag("2", "MA")]);

    assert_eq!(tags.by_name("KA"), Some(&tag("1", "KA")));
    assert_eq!(tags.by_name("MA"), Some(&tag("2", "MA")));
    assert_eq!(tags.by_name("400"), None);
  }

  #[test]
  fn resolve_fails_on_missing_meta_tag() {
    let tags = TagSet::new([
      tag("1", "New"),
      tag("2", "Updated Name"),
      tag("3", "Updated Resources"),
    ]);

    let err = MetaTags::resolve(&tags).unwrap_err();
    assert!(err.to_string().contains("Updated Due Date"), "{err}");
  }
}
