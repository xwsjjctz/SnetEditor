//! Pure state of the picture admin page: the queued operations, the group tree as rows, and the
//! checks that run before anything is queued. No file access here; `work.rs` does the I/O.

use snet_protocol::picture_edit::{
    GroupItem, GroupSection, GroupTree, PicGroupFile, PicProjectFile, PictureKind,
    INVALID_NAME_CHARS, MAX_NAME_LEN,
};
use std::collections::{HashMap, HashSet};

/// The root group of every picture project (`PicGroup.cfg`, gid 0).
pub const ROOT_GROUP: &str = "Root";

/// One queued edit. Applied in order, to a fresh in-memory copy of the source project.
#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum PicOp {
    SetPopupTarget {
        picture: String,
        object: u32,
        event: String,
        from: String,
        target: String,
    },
    NewPicture {
        name: String,
        kind: PictureKind,
        group: String,
        width: f64,
        height: f64,
    },
    DeletePicture {
        name: String,
    },
    RenamePicture {
        from: String,
        to: String,
    },
    CopyPicture {
        from: String,
        to: String,
        group: String,
    },
    MovePicture {
        name: String,
        group: String,
    },
    AddGroup {
        parent: String,
        name: String,
    },
    DeleteGroup {
        name: String,
    },
    RenameGroup {
        from: String,
        to: String,
    },
    SetStartup {
        name: String,
    },
    SetOrder {
        names: Vec<String>,
    },
    /// Also accept the tagged operations used in CLI pic edit specifications.
    #[serde(untagged)]
    Action(Box<super::actions::PicOp>),
}

/// How a queued step changes the project, for the change list (add / edit / remove).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Add,
    Edit,
    Remove,
}

impl PicOp {
    /// One line in Chinese for the change list.
    pub fn label(&self) -> String {
        match self {
            PicOp::NewPicture {
                name,
                kind,
                group,
                width,
                height,
            } => match kind {
                PictureKind::Main => format!("新建主画面 {name}（{width:.0}×{height:.0}）"),
                PictureKind::Popup => {
                    format!("新建弹窗 {name} 于组 {group}（{width:.0}×{height:.0}）")
                }
            },
            PicOp::DeletePicture { name } => format!("删除画面 {name}"),
            PicOp::RenamePicture { from, to } => format!("改名 {from} → {to}"),
            PicOp::CopyPicture { from, to, group } => format!("复制 {from} → {to}（组 {group}）"),
            PicOp::MovePicture { name, group } => format!("移动 {name} → 组 {group}"),
            PicOp::AddGroup { parent, name } => format!("新建组 {name}（上级 {parent}）"),
            PicOp::DeleteGroup { name } => format!("删除组 {name}（连同组内画面）"),
            PicOp::RenameGroup { from, to } => format!("组改名 {from} → {to}"),
            PicOp::SetPopupTarget {
                picture,
                object,
                event,
                from,
                target,
            } => format!("{picture} 对象 {object} 的 {event} 弹窗 {from} → {target}"),
            PicOp::SetStartup { name } => format!("启动画面设为 {name}"),
            PicOp::SetOrder { names } => format!("主画面顺序（{} 个）", names.len()),
            PicOp::Action(op) => format!("{op:?}"),
        }
    }

    pub fn step_kind(&self) -> StepKind {
        match self {
            PicOp::NewPicture { .. } | PicOp::CopyPicture { .. } | PicOp::AddGroup { .. } => {
                StepKind::Add
            }
            PicOp::DeletePicture { .. } | PicOp::DeleteGroup { .. } => StepKind::Remove,
            _ => StepKind::Edit,
        }
    }
}

/// One row of the group tree (the view flattens the tree into these).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub enum TreeRow {
    Group {
        gid: u32,
        name: String,
        depth: usize,
        /// Pictures directly in this group.
        pictures: usize,
    },
    Picture {
        name: String,
        group: String,
        depth: usize,
        kind: Option<u32>,
        width: Option<f64>,
        height: Option<f64>,
    },
}

impl TreeRow {
    pub fn depth(&self) -> usize {
        match self {
            TreeRow::Group { depth, .. } | TreeRow::Picture { depth, .. } => *depth,
        }
    }
}

/// A picture as the project lists it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PicInfo {
    pub name: String,
    pub group: String,
    pub id: Option<u32>,
    pub kind: Option<u32>,
    pub serial: Option<u32>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

/// Everything the page shows about a project, read from `PicGroup.cfg` and `PicProject.cfg`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Snapshot {
    pub tree: Vec<TreeRow>,
    pub pictures: Vec<PicInfo>,
    /// Group names in tree order (for the target-group choice).
    pub groups: Vec<String>,
    pub startup: Option<String>,
    /// `<prj_pic_order>`: main pictures in tab order.
    pub order: Vec<String>,
}

fn field_f64(item: &GroupItem, at: usize) -> Option<f64> {
    item.fields.get(at).and_then(|f| f.trim().parse().ok())
}

/// Build the snapshot from the parsed group and project files.
pub fn snapshot(groups: &PicGroupFile, project: &PicProjectFile) -> Snapshot {
    let tree = flatten(groups);
    let mut pictures = Vec::new();
    for section in &groups.sections {
        for item in &section.items {
            pictures.push(PicInfo {
                name: item.name.clone(),
                group: section.name.clone(),
                id: item.id(),
                kind: item.kind(),
                serial: item.serial(),
                width: field_f64(item, 5),
                height: field_f64(item, 6),
            });
        }
    }
    let mut group_names = Vec::new();
    for row in &tree {
        if let TreeRow::Group { name, .. } = row {
            group_names.push(name.clone());
        }
    }
    Snapshot {
        tree,
        pictures,
        groups: group_names,
        startup: project.startup_picture(),
        order: project.order.clone(),
    }
}

/// Flatten the group tree depth first: each group, its pictures, then its child groups.
/// Groups that the tree section does not reach are appended at the end, so nothing is lost.
pub fn flatten(groups: &PicGroupFile) -> Vec<TreeRow> {
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut items: HashMap<u32, &GroupSection> = HashMap::new();
    for section in &groups.sections {
        names
            .entry(section.gid)
            .or_insert_with(|| section.name.clone());
        items.insert(section.gid, section);
    }
    for GroupTree {
        name,
        gid,
        children: kids,
    } in &groups.tree
    {
        names.entry(*gid).or_insert_with(|| name.clone());
        for (child, child_name) in kids {
            names.entry(*child).or_insert_with(|| child_name.clone());
            children.entry(*gid).or_default().push(*child);
        }
    }
    let mut ids: Vec<u32> = names.keys().copied().collect();
    ids.sort_unstable();
    let child_ids: HashSet<u32> = children.values().flatten().copied().collect();

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut roots: Vec<u32> = ids
        .iter()
        .copied()
        .filter(|id| !child_ids.contains(id))
        .collect();
    if roots.is_empty() {
        roots = ids.clone();
    }
    for root in roots {
        emit(root, 0, &names, &children, &items, &mut seen, &mut out);
    }
    // Groups in a cycle or otherwise unreached: keep them visible.
    for id in ids {
        if !seen.contains(&id) {
            emit(id, 0, &names, &children, &items, &mut seen, &mut out);
        }
    }
    out
}

fn emit(
    gid: u32,
    depth: usize,
    names: &HashMap<u32, String>,
    children: &HashMap<u32, Vec<u32>>,
    items: &HashMap<u32, &GroupSection>,
    seen: &mut HashSet<u32>,
    out: &mut Vec<TreeRow>,
) {
    if !seen.insert(gid) {
        return;
    }
    let name = names.get(&gid).cloned().unwrap_or_default();
    let section = items.get(&gid);
    out.push(TreeRow::Group {
        gid,
        name: name.clone(),
        depth,
        pictures: section.map_or(0, |s| s.items.len()),
    });
    if let Some(section) = section {
        for item in &section.items {
            out.push(TreeRow::Picture {
                name: item.name.clone(),
                group: name.clone(),
                depth: depth + 1,
                kind: item.kind(),
                width: field_f64(item, 5),
                height: field_f64(item, 6),
            });
        }
    }
    if let Some(kids) = children.get(&gid) {
        for kid in kids {
            emit(*kid, depth + 1, names, children, items, seen, out);
        }
    }
}

/// Why a picture or group name cannot be used, in Chinese. `None` when the name is fine.
pub fn check_new_name(name: &str, taken: &HashSet<String>) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some("名称不能为空".into());
    }
    if name.chars().any(|c| INVALID_NAME_CHARS.contains(c)) {
        return Some(format!("名称不能含有这些字符：{INVALID_NAME_CHARS}"));
    }
    // The vendor editor counts GBK bytes: ASCII is one byte, Chinese two.
    let bytes: usize = name.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    if bytes > MAX_NAME_LEN {
        return Some(format!(
            "名称太长（最多 {MAX_NAME_LEN} 个 GBK 字节，汉字算 2 个）"
        ));
    }
    if taken.contains(name) {
        return Some(format!("已经有名为 {name} 的画面或组"));
    }
    None
}

/// Parse a width or height typed by the operator. Positive, finite, below 10000 pixels.
pub fn parse_size(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .trim()
        .parse()
        .map_err(|_| "宽和高要填数字（像素）".to_owned())?;
    if !value.is_finite() || value <= 0.0 || value > 10_000.0 {
        return Err("宽和高要在 1 到 10000 之间".into());
    }
    Ok(value)
}

/// Names of every picture and group in a snapshot (for duplicate checks).
pub fn taken_names(snapshot: &Snapshot) -> HashSet<String> {
    let mut names: HashSet<String> = snapshot.pictures.iter().map(|p| p.name.clone()).collect();
    names.extend(snapshot.groups.iter().cloned());
    names
}

/// The main pictures in tab order, with the ones the snapshot knows appended (same rule as the
/// vendor list: `PicProject.cfg` order first, the rest after it).
pub fn main_order(snapshot: &Snapshot) -> Vec<String> {
    let mains: Vec<String> = snapshot
        .pictures
        .iter()
        .filter(|p| p.kind == Some(0))
        .map(|p| p.name.clone())
        .collect();
    let mut order: Vec<String> = snapshot
        .order
        .iter()
        .filter(|name| mains.contains(name))
        .cloned()
        .collect();
    for name in mains {
        if !order.contains(&name) {
            order.push(name);
        }
    }
    order
}

/// Move `name` one place up (`delta` -1) or down (`delta` +1) in `order`. `None` when that is
/// not possible (already at the edge, or not in the list).
pub fn move_in_order(order: &[String], name: &str, delta: isize) -> Option<Vec<String>> {
    let at = order.iter().position(|n| n == name)? as isize;
    let to = at + delta;
    if to < 0 || to >= order.len() as isize {
        return None;
    }
    let mut next = order.to_vec();
    next.swap(at as usize, to as usize);
    Some(next)
}

/// Default name of the write target: a sibling of the project, never inside it.
pub fn default_target(root: &std::path::Path, stamp: &str) -> std::path::PathBuf {
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    let parent = root
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    parent.join(format!("{name}_画面副本_{stamp}"))
}

/// Whether a picture or a group of the snapshot is a main picture (for the startup and the order
/// choices).
pub fn is_main(snapshot: &Snapshot, name: &str) -> bool {
    snapshot
        .pictures
        .iter()
        .any(|p| p.name == name && p.kind == Some(0))
}

/// Ops that the page allows queueing on the given snapshot. Returns the reason when refused.
pub fn check_op(op: &PicOp, snapshot: &Snapshot) -> Result<(), String> {
    let has_picture = |name: &str| snapshot.pictures.iter().any(|p| p.name == name);
    let has_group = |name: &str| snapshot.groups.iter().any(|g| g == name);
    match op {
        PicOp::NewPicture { name, group, .. } => {
            if let Some(reason) = check_new_name(name, &taken_names(snapshot)) {
                return Err(reason);
            }
            if !has_group(group) {
                return Err(format!("没有组 {group}"));
            }
        }
        PicOp::SetPopupTarget {
            picture,
            target,
            event,
            ..
        } => {
            event_id(event)?;
            for name in [picture, target] {
                if !has_picture(name) {
                    return Err(format!("没有画面 {name}"));
                }
            }
        }
        PicOp::DeletePicture { name } | PicOp::SetStartup { name } => {
            if !has_picture(name) {
                return Err(format!("没有画面 {name}"));
            }
        }
        PicOp::RenamePicture { from, to } => {
            if !has_picture(from) {
                return Err(format!("没有画面 {from}"));
            }
            if let Some(reason) = check_new_name(to, &taken_names(snapshot)) {
                return Err(reason);
            }
        }
        PicOp::CopyPicture { from, to, group } => {
            if !has_picture(from) {
                return Err(format!("没有画面 {from}"));
            }
            if let Some(reason) = check_new_name(to, &taken_names(snapshot)) {
                return Err(reason);
            }
            if !has_group(group) {
                return Err(format!("没有组 {group}"));
            }
        }
        PicOp::MovePicture { name, group } => {
            if !has_picture(name) {
                return Err(format!("没有画面 {name}"));
            }
            if !has_group(group) {
                return Err(format!("没有组 {group}"));
            }
        }
        PicOp::AddGroup { parent, name } => {
            if !has_group(parent) {
                return Err(format!("没有组 {parent}"));
            }
            if let Some(reason) = check_new_name(name, &taken_names(snapshot)) {
                return Err(reason);
            }
        }
        PicOp::DeleteGroup { name } => {
            if name == ROOT_GROUP {
                return Err("根组不能删除".into());
            }
            if !has_group(name) {
                return Err(format!("没有组 {name}"));
            }
        }
        PicOp::RenameGroup { from, to } => {
            if from == ROOT_GROUP {
                return Err("根组不能改名".into());
            }
            if !has_group(from) {
                return Err(format!("没有组 {from}"));
            }
            if let Some(reason) = check_new_name(to, &taken_names(snapshot)) {
                return Err(reason);
            }
        }
        PicOp::Action(_) => {} // Validated by the same editor as pic edit.
        PicOp::SetOrder { names } => {
            for name in names {
                if !has_picture(name) {
                    return Err(format!("没有画面 {name}"));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use snet_protocol::picture_edit::GroupItem;

    fn item(name: &str, id: u32, kind: u32, w: u32, h: u32, serial: u32) -> GroupItem {
        GroupItem::new(name, id, kind, 0.0, 0.0, w as f64, h as f64, serial)
    }

    fn sample_groups() -> PicGroupFile {
        PicGroupFile {
            sections: vec![
                GroupSection {
                    name: ROOT_GROUP.into(),
                    gid: 0,
                    items: vec![item("主画面A", 1001, 0, 1920, 1080, 1)],
                },
                GroupSection {
                    name: "泵组".into(),
                    gid: 1,
                    items: vec![item("M0101", 1002, 1, 180, 380, 2)],
                },
                GroupSection {
                    name: "罐区".into(),
                    gid: 2,
                    items: vec![],
                },
            ],
            tree: vec![
                GroupTree {
                    name: ROOT_GROUP.into(),
                    gid: 0,
                    children: vec![(1, "泵组".into()), (2, "罐区".into())],
                },
                GroupTree {
                    name: "泵组".into(),
                    gid: 1,
                    children: vec![],
                },
                GroupTree {
                    name: "罐区".into(),
                    gid: 2,
                    children: vec![],
                },
            ],
        }
    }

    fn sample_project() -> PicProjectFile {
        PicProjectFile {
            general: vec![],
            order: vec!["主画面A".into(), "主画面B".into()],
            user: vec![],
        }
    }

    #[test]
    fn the_tree_lists_groups_then_their_pictures_depth_first() {
        let rows = flatten(&sample_groups());
        let labels: Vec<String> = rows
            .iter()
            .map(|row| match row {
                TreeRow::Group { name, depth, .. } => format!("{depth}:G:{name}"),
                TreeRow::Picture { name, depth, .. } => format!("{depth}:P:{name}"),
            })
            .collect();
        assert_eq!(
            labels,
            vec![
                "0:G:Root",
                "1:P:主画面A",
                "1:G:泵组",
                "2:P:M0101",
                "1:G:罐区",
            ]
        );
    }

    #[test]
    fn snapshot_reads_kinds_sizes_and_startup() {
        let mut project = sample_project();
        project.general = vec![String::new(); 6];
        project.set_startup_picture("主画面A");
        let snap = snapshot(&sample_groups(), &project);
        assert_eq!(snap.startup.as_deref(), Some("主画面A"));
        assert_eq!(snap.groups, vec!["Root", "泵组", "罐区"]);
        let pump = snap.pictures.iter().find(|p| p.name == "M0101").unwrap();
        assert_eq!(pump.kind, Some(1));
        assert_eq!((pump.width, pump.height), (Some(180.0), Some(380.0)));
        assert_eq!(pump.group, "泵组");
        assert_eq!(pump.serial, Some(2));
    }

    #[test]
    fn main_order_keeps_the_saved_order_and_appends_new_mains() {
        let snap = snapshot(&sample_groups(), &sample_project());
        // 主画面B is not in the groups, 主画面A is the only main picture.
        assert_eq!(main_order(&snap), vec!["主画面A"]);
        let mut snap = snap;
        snap.pictures.push(PicInfo {
            name: "主画面C".into(),
            group: ROOT_GROUP.into(),
            id: None,
            kind: Some(0),
            serial: None,
            width: None,
            height: None,
        });
        snap.order = vec!["主画面C".into()];
        assert_eq!(main_order(&snap), vec!["主画面C", "主画面A"]);
    }

    #[test]
    fn move_in_order_stops_at_the_edges() {
        let order: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(
            move_in_order(&order, "b", -1),
            Some(vec!["b".into(), "a".into(), "c".into()])
        );
        assert_eq!(move_in_order(&order, "a", -1), None);
        assert_eq!(move_in_order(&order, "c", 1), None);
        assert_eq!(move_in_order(&order, "z", 1), None);
    }

    #[test]
    fn names_are_checked_before_they_are_queued() {
        let taken: HashSet<String> = ["Root", "泵组"].iter().map(|s| s.to_string()).collect();
        assert!(check_new_name("", &taken).is_some());
        assert!(check_new_name("a/b", &taken).is_some());
        assert!(check_new_name("泵组", &taken).is_some());
        assert!(check_new_name("M0102", &taken).is_none());
        let long = "字".repeat(40);
        assert!(check_new_name(&long, &taken).is_some());
    }

    #[test]
    fn sizes_must_be_positive_numbers() {
        assert_eq!(parse_size("300"), Ok(300.0));
        assert!(parse_size("0").is_err());
        assert!(parse_size("-3").is_err());
        assert!(parse_size("abc").is_err());
        assert!(parse_size("20000").is_err());
    }

    #[test]
    fn ops_are_checked_against_the_snapshot() {
        let snap = snapshot(&sample_groups(), &sample_project());
        let delete_root = PicOp::DeleteGroup {
            name: ROOT_GROUP.into(),
        };
        assert!(check_op(&delete_root, &snap).is_err());
        let missing = PicOp::DeletePicture {
            name: "无此画面".into(),
        };
        assert!(check_op(&missing, &snap).is_err());
        let ok = PicOp::MovePicture {
            name: "M0101".into(),
            group: "罐区".into(),
        };
        assert!(check_op(&ok, &snap).is_ok());
        let clash = PicOp::NewPicture {
            name: "M0101".into(),
            kind: PictureKind::Popup,
            group: "泵组".into(),
            width: 100.0,
            height: 100.0,
        };
        assert!(check_op(&clash, &snap).is_err());
    }

    #[test]
    fn labels_and_step_kinds_match_the_operation() {
        let del = PicOp::DeletePicture { name: "x".into() };
        assert_eq!(del.step_kind(), StepKind::Remove);
        assert!(del.label().contains("删除"));
        let add = PicOp::AddGroup {
            parent: ROOT_GROUP.into(),
            name: "新组".into(),
        };
        assert_eq!(add.step_kind(), StepKind::Add);
    }

    #[test]
    fn default_target_is_a_sibling_of_the_project() {
        let root = std::path::Path::new("D:/projects/Demo");
        let target = default_target(root, "20261119_101010");
        assert_eq!(target.parent(), root.parent());
        assert!(target
            .to_string_lossy()
            .contains("Demo_画面副本_20261119_101010"));
    }
}

pub fn event_id(event: &str) -> Result<i64, String> {
    let name = event.trim();
    if let Ok(id) = name.parse::<i64>() {
        return Ok(id);
    }
    let id = match name.to_ascii_lowercase().replace('-', "_").as_str() {
        "left_down" => 1,
        "left_click" => 2,
        "left_double_click" => 3,
        "right_down" => 4,
        "right_click" => 5,
        "right_double_click" => 6,
        "mouse_move" => 7,
        "mouse_enter" => 8,
        "mouse_leave" => 9,
        "key_down" => 10,
        "key_up" => 11,
        "init" => 12,
        "destroy" => 13,
        "show" => 14,
        "hide" => 15,
        "timer" => 16,
        other => {
            return Err(format!(
                "unknown event {other:?} (left_click / left_down / … or a number)"
            ))
        }
    };
    Ok(id)
}
