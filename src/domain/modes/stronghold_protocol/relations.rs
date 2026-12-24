//! Resolve only verified, local edges. Paths use the source entry's view root.
use super::super::{ModeLink, ModeLinkTarget};
use super::{DataView, Entry, ModeEntry, ModeEntryDetail, ModeNodeSummary};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(PartialEq)]
pub(super) struct Edge {
    relation: &'static str,
    category: &'static str,
    id: String,
    label: String,
    resolved: bool,
}
pub(super) type CategoryRelations = BTreeMap<String, Vec<Edge>>;
#[derive(Default)]
pub(super) struct Relations(BTreeMap<&'static str, CategoryRelations>);
impl Relations {
    pub(super) fn take(&mut self, category: &str) -> CategoryRelations {
        self.0.remove(category).unwrap_or_default()
    }
    pub(super) fn add(
        &mut self,
        source: (&'static str, &str),
        relation: &'static str,
        target: (&'static str, &str),
        label: &str,
        resolved: bool,
    ) {
        if target.1.trim().is_empty() {
            return;
        }
        let edges = self
            .0
            .entry(source.0)
            .or_default()
            .entry(source.1.into())
            .or_default();
        let edge = Edge {
            relation,
            category: target.0,
            id: target.1.into(),
            label: label.into(),
            resolved,
        };
        if !edges.contains(&edge) {
            edges.push(edge);
        }
    }
}

struct Linked {
    entry: Entry,
    edges: Vec<Edge>,
}
pub(super) fn attach(entry: Entry, edges: Vec<Edge>) -> Entry {
    if edges.is_empty() {
        entry
    } else {
        Arc::new(Linked { entry, edges })
    }
}
impl ModeEntry for Linked {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail {
        let mut detail = self.entry.detail(view, summary);
        let season = summary.path.rsplitn(3, '/').last().unwrap_or_default();
        for e in &self.edges {
            let path = format!("{season}/{}/{}", e.category, e.id);
            detail.links.push(ModeLink::direct(
                e.relation,
                &e.id,
                Some(&e.label),
                e.resolved.then(|| ModeLinkTarget {
                    tool: "get_mode_entry",
                    args: json!({"path":path}),
                }),
            ));
        }
        detail
    }
}
