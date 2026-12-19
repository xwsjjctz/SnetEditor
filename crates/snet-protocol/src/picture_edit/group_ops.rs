//! Group tree editing on [`PicGroupFile`]: add a child group, delete a group, rename a group.

use crate::error::{Error, Result};
use crate::picture_edit::config::{GroupItem, GroupSection, GroupTree, PicGroupFile, FIELD_SEP};

/// Group ids in the order the vendor writer lists them: depth first, children in tree order,
/// starting at the root (`gid` 0).
fn dfs_gids(file: &PicGroupFile) -> Vec<u32> {
    fn visit(file: &PicGroupFile, gid: u32, out: &mut Vec<u32>) {
        if out.contains(&gid) {
            return;
        }
        out.push(gid);
        if let Some(tree) = file.tree.iter().find(|t| t.gid == gid) {
            for (child, _) in &tree.children {
                visit(file, *child, out);
            }
        }
    }
    let mut out = Vec::new();
    visit(file, 0, &mut out);
    out
}

impl PicGroupFile {
    /// Whether the sections and tree sections are in depth-first order (true for the files
    /// the vendor editor writes).
    pub fn is_dfs_ordered(&self) -> bool {
        let order = dfs_gids(self);
        let sections: Vec<u32> = self.sections.iter().map(|s| s.gid).collect();
        let tree: Vec<u32> = self.tree.iter().map(|t| t.gid).collect();
        sections == order && tree == order
    }

    /// Put sections and tree sections into depth-first order (groups unreachable from the
    /// root keep their relative order at the end).
    pub fn normalize_order(&mut self) {
        let order = dfs_gids(self);
        let rank = |gid: u32| order.iter().position(|g| *g == gid).unwrap_or(usize::MAX);
        self.sections.sort_by_key(|s| rank(s.gid));
        self.tree.sort_by_key(|t| rank(t.gid));
    }

    pub fn group_by_gid(&self, gid: u32) -> Option<&GroupSection> {
        self.sections.iter().find(|s| s.gid == gid)
    }

    pub fn group_by_name(&self, name: &str) -> Option<&GroupSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// Parent group id of `gid`.
    pub fn parent_of(&self, gid: u32) -> Option<u32> {
        self.tree
            .iter()
            .find(|t| t.children.iter().any(|(child, _)| *child == gid))
            .map(|t| t.gid)
    }

    /// All descendants of `gid` (not including it), depth first.
    pub fn descendants(&self, gid: u32) -> Vec<u32> {
        fn visit(file: &PicGroupFile, gid: u32, out: &mut Vec<u32>) {
            if let Some(tree) = file.tree.iter().find(|t| t.gid == gid) {
                for (child, _) in &tree.children {
                    out.push(*child);
                    visit(file, *child, out);
                }
            }
        }
        let mut out = Vec::new();
        visit(self, gid, &mut out);
        out
    }

    /// Add an empty child group under `parent_gid`: the new id is
    /// the next free one above the largest in the file.
    pub fn add_group(&mut self, parent_gid: u32, name: &str) -> Result<u32> {
        if self.group_by_gid(parent_gid).is_none() {
            return Err(Error::InvalidArgument(format!(
                "no group with id {parent_gid}"
            )));
        }
        if self.group_by_name(name).is_some() {
            return Err(Error::InvalidArgument(format!(
                "group {name} already exists"
            )));
        }
        if name.is_empty() || name.contains(['*', '[', ']', '<', '>', '=', '\r', '\n', FIELD_SEP]) {
            return Err(Error::InvalidArgument(format!(
                "invalid group name {name:?}"
            )));
        }
        let gid = self.max_gid() + 1;
        self.sections.push(GroupSection {
            name: name.to_owned(),
            gid,
            items: Vec::new(),
        });
        self.tree.push(GroupTree {
            name: name.to_owned(),
            gid,
            children: Vec::new(),
        });
        if let Some(parent) = self.tree.iter_mut().find(|t| t.gid == parent_gid) {
            parent.children.push((gid, name.to_owned()));
        }
        self.normalize_order();
        Ok(gid)
    }

    /// Remove a group, its descendants and the pictures listed in them. Returns the removed
    /// picture names (their files must be deleted by the caller). The root cannot go.
    pub fn remove_group(&mut self, gid: u32) -> Result<Vec<String>> {
        if gid == 0 {
            return Err(Error::InvalidArgument(
                "the root group cannot be deleted".into(),
            ));
        }
        if self.group_by_gid(gid).is_none() {
            return Err(Error::InvalidArgument(format!("no group with id {gid}")));
        }
        let mut gone = self.descendants(gid);
        gone.push(gid);
        let mut pictures = Vec::new();
        for section in self.sections.iter().filter(|s| gone.contains(&s.gid)) {
            pictures.extend(section.items.iter().map(|i| i.name.clone()));
        }
        self.sections.retain(|s| !gone.contains(&s.gid));
        self.tree.retain(|t| !gone.contains(&t.gid));
        for tree in &mut self.tree {
            tree.children.retain(|(child, _)| !gone.contains(child));
        }
        Ok(pictures)
    }

    /// Rename a group (section, tree section and the parent's child entry).
    pub fn rename_group(&mut self, gid: u32, name: &str) -> Result<()> {
        if self.group_by_name(name).is_some() {
            return Err(Error::InvalidArgument(format!(
                "group {name} already exists"
            )));
        }
        let mut found = false;
        for section in self.sections.iter_mut().filter(|s| s.gid == gid) {
            section.name = name.to_owned();
            found = true;
        }
        for tree in &mut self.tree {
            if tree.gid == gid {
                tree.name = name.to_owned();
            }
            for child in &mut tree.children {
                if child.0 == gid {
                    child.1 = name.to_owned();
                }
            }
        }
        if found {
            Ok(())
        } else {
            Err(Error::InvalidArgument(format!("no group with id {gid}")))
        }
    }

    /// Append a picture line to a group (no existing name allowed).
    pub fn add_item(&mut self, gid: u32, item: GroupItem) -> Result<()> {
        let section = self
            .sections
            .iter_mut()
            .find(|s| s.gid == gid)
            .ok_or_else(|| Error::InvalidArgument(format!("no group with id {gid}")))?;
        section.items.push(item);
        Ok(())
    }

    /// Remove a picture line; returns it.
    pub fn remove_item(&mut self, name: &str) -> Option<GroupItem> {
        for section in &mut self.sections {
            if let Some(at) = section.items.iter().position(|i| i.name == name) {
                return Some(section.items.remove(at));
            }
        }
        None
    }

    /// Rename a picture line in place.
    pub fn rename_item(&mut self, old: &str, new: &str) -> bool {
        for section in &mut self.sections {
            if let Some(item) = section.items.iter_mut().find(|i| i.name == old) {
                item.name = new.to_owned();
                return true;
            }
        }
        false
    }
}
