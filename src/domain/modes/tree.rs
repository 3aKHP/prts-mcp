//! Ordered provider-owned directory trees with arbitrary depth.

use std::collections::BTreeMap;

use crate::domain::view::DataView;

use super::{
    valid_segment, DirLookup, EntryLookup, ModeEntryDetail, ModeNodeSummary, ModeNodeType,
    ModeSearchRecord, MountedMode,
};

pub(super) trait ModeEntry: Send + Sync {
    fn detail(&self, view: &DataView, summary: &ModeNodeSummary) -> ModeEntryDetail;
}

pub(super) struct ModeTree<E> {
    pub root: ModeDirectory<E>,
    pub records: Vec<ModeSearchRecord>,
}

impl<E> ModeTree<E> {
    pub fn new(mount_id: &str, name: &str) -> Self {
        Self {
            root: ModeDirectory::new(format!("/{mount_id}"), name, None),
            records: Vec::new(),
        }
    }
}

pub(super) struct ModeDirectory<E> {
    summary: ModeNodeSummary,
    children: BTreeMap<String, ModeNode<E>>,
}

enum ModeNode<E> {
    Dir(ModeDirectory<E>),
    Entry(ModeNodeSummary, E),
}

impl<E> ModeDirectory<E> {
    fn new(path: String, name: &str, subtitle: Option<String>) -> Self {
        Self {
            summary: ModeNodeSummary {
                path,
                kind: ModeNodeType::Dir,
                name: name.to_owned(),
                subtitle,
                count: None,
            },
            children: BTreeMap::new(),
        }
    }

    pub fn child_path(&self, id: &str) -> String {
        format!("{}/{id}", self.summary.path)
    }

    pub fn add_dir(
        &mut self,
        id: &str,
        name: &str,
        subtitle: Option<String>,
    ) -> Result<&mut Self, String> {
        let dir = Self::new(self.child_path(id), name, subtitle);
        match self.insert(id, ModeNode::Dir(dir))? {
            ModeNode::Dir(dir) => Ok(dir),
            ModeNode::Entry(..) => unreachable!("just inserted a directory"),
        }
    }

    pub fn add_entry(
        &mut self,
        id: &str,
        name: String,
        subtitle: String,
        data: E,
    ) -> Result<(), String> {
        let summary = ModeNodeSummary {
            path: self.child_path(id),
            kind: ModeNodeType::Entry,
            name,
            subtitle: Some(subtitle),
            count: None,
        };
        self.insert(id, ModeNode::Entry(summary, data))?;
        Ok(())
    }

    fn insert(&mut self, id: &str, node: ModeNode<E>) -> Result<&mut ModeNode<E>, String> {
        if !valid_segment(id) {
            return Err(format!(
                "玩法数据 {} 包含无效 ID：{id:?}。",
                self.summary.path
            ));
        }
        match self.children.entry(id.to_owned()) {
            std::collections::btree_map::Entry::Vacant(slot) => Ok(slot.insert(node)),
            std::collections::btree_map::Entry::Occupied(_) => Err(format!(
                "玩法数据 {} 包含重复 ID：{id:?}。",
                self.summary.path
            )),
        }
    }

    fn summary(&self) -> ModeNodeSummary {
        let mut summary = self.summary.clone();
        summary.count = Some(self.children.len());
        summary
    }
}

enum NodeRef<'a, E> {
    Dir(&'a ModeDirectory<E>),
    Entry(&'a ModeNodeSummary, &'a E),
}

impl<E> ModeTree<E> {
    fn lookup(&self, segments: &[&str]) -> Option<NodeRef<'_, E>> {
        let mut dir = &self.root;
        for (index, segment) in segments.iter().enumerate() {
            match dir.children.get(*segment)? {
                ModeNode::Dir(child) => dir = child,
                ModeNode::Entry(summary, entry) => {
                    return (index + 1 == segments.len()).then_some(NodeRef::Entry(summary, entry));
                }
            }
        }
        Some(NodeRef::Dir(dir))
    }
}

impl<E: ModeEntry> MountedMode for ModeTree<E> {
    fn mount_summary(&self) -> ModeNodeSummary {
        self.root.summary()
    }

    fn list_dir(&self, segments: &[&str]) -> Result<DirLookup, String> {
        Ok(match self.lookup(segments) {
            Some(NodeRef::Dir(dir)) => DirLookup::Found(
                dir.children
                    .values()
                    .map(|node| match node {
                        ModeNode::Dir(dir) => dir.summary(),
                        ModeNode::Entry(summary, _) => summary.clone(),
                    })
                    .collect(),
            ),
            Some(NodeRef::Entry(summary, _)) => DirLookup::IsEntry(summary.path.clone()),
            None => DirLookup::NotFound,
        })
    }

    fn get_entry(&self, view: &DataView, segments: &[&str]) -> Result<EntryLookup, String> {
        Ok(match self.lookup(segments) {
            Some(NodeRef::Dir(dir)) => EntryLookup::IsDir(dir.summary.path.clone()),
            Some(NodeRef::Entry(summary, entry)) => EntryLookup::Found(entry.detail(view, summary)),
            None => EntryLookup::NotFound,
        })
    }

    fn search_records(&self) -> &[ModeSearchRecord] {
        &self.records
    }
}
