//! The picture tree: the pictures of `GET /pictures` grouped as the project keeps them, and the
//! picture to open first. Pure: the tree is only read, never changed here.

use crate::model::PictureList;
use serde_json::Value;

/// What a picture is used for: a main picture fills the canvas, a popup opens beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Main,
    Popup,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub role: Role,
    /// The `.pic` file is in the project folder; without it the picture cannot be drawn.
    pub file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Catalog {
    /// A picture folder exists in the project.
    pub available: bool,
    /// The picture the project opens first.
    pub startup: Option<String>,
    pub groups: Vec<Group>,
}

impl Catalog {
    /// Group the list in the order the server gives it (first appearance of each group).
    pub fn from_list(list: &PictureList) -> Self {
        let mut groups: Vec<Group> = Vec::new();
        for picture in &list.pictures {
            let entry = Entry {
                name: picture.name.clone(),
                role: role_of(&picture.kind),
                file: picture.file,
            };
            match groups.iter_mut().find(|group| group.name == picture.group) {
                Some(group) => group.entries.push(entry),
                None => groups.push(Group {
                    name: picture.group.clone(),
                    entries: vec![entry],
                }),
            }
        }
        Self {
            available: list.available,
            startup: list.startup.clone(),
            groups,
        }
    }

    /// The entry with this name (case-insensitive, as the vendor compares names).
    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.groups
            .iter()
            .flat_map(|group| group.entries.iter())
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
    }

    /// The picture to open first: the startup picture when it can be drawn, else the first main
    /// picture that can be drawn, else the first picture that can be drawn.
    pub fn default_picture(&self) -> Option<String> {
        if let Some(startup) = &self.startup {
            if self.find(startup).is_some_and(|entry| entry.file) {
                return Some(startup.clone());
            }
        }
        let drawable = || {
            self.groups
                .iter()
                .flat_map(|group| group.entries.iter())
                .filter(|entry| entry.file)
        };
        drawable()
            .find(|entry| entry.role == Role::Main)
            .or_else(|| drawable().next())
            .map(|entry| entry.name.clone())
    }

    pub fn len(&self) -> usize {
        self.groups.iter().map(|group| group.entries.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The server writes `"main"`, `"popup"`, a number (0 main, 1 popup), or nothing.
pub fn role_of(kind: &Value) -> Role {
    match kind {
        Value::String(text) if text.eq_ignore_ascii_case("main") => Role::Main,
        Value::String(text) if text.eq_ignore_ascii_case("popup") => Role::Popup,
        Value::Number(number) => match number.as_i64() {
            Some(0) => Role::Main,
            Some(1) => Role::Popup,
            _ => Role::Other,
        },
        _ => Role::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list(entries: Value, startup: Option<&str>) -> PictureList {
        serde_json::from_value(json!({
            "available": true,
            "startup": startup,
            "second": null,
            "order": [],
            "pictures": entries,
        }))
        .expect("list parses")
    }

    fn picture(name: &str, group: &str, kind: Value, file: bool) -> Value {
        json!({
            "name": name, "group": group, "group_index": 0, "kind": kind,
            "width": 1920, "height": 1080, "id": 1, "serial": 1, "file": file,
        })
    }

    #[test]
    fn pictures_group_in_the_order_the_server_gives() {
        let catalog = Catalog::from_list(&list(
            json!([
                picture("A", "Root", json!("main"), true),
                picture("B", "Sub", json!("popup"), true),
                picture("C", "Root", json!(0), false),
            ]),
            None,
        ));
        let names: Vec<(&str, usize)> = catalog
            .groups
            .iter()
            .map(|group| (group.name.as_str(), group.entries.len()))
            .collect();
        assert_eq!(names, vec![("Root", 2), ("Sub", 1)]);
        assert_eq!(catalog.find("b").map(|e| e.role), Some(Role::Popup));
        assert_eq!(catalog.find("c").map(|e| e.file), Some(false));
        assert_eq!(catalog.len(), 3);
    }

    #[test]
    fn the_startup_picture_wins_when_it_can_be_drawn() {
        let catalog = Catalog::from_list(&list(
            json!([
                picture("A", "Root", json!("main"), true),
                picture("S", "Root", json!("main"), true),
            ]),
            Some("S"),
        ));
        assert_eq!(catalog.default_picture().as_deref(), Some("S"));
    }

    #[test]
    fn without_a_drawable_startup_the_first_drawable_main_is_used() {
        let catalog = Catalog::from_list(&list(
            json!([
                picture("P", "Root", json!("popup"), true),
                picture("M", "Root", json!("main"), false),
                picture("N", "Root", json!("main"), true),
            ]),
            Some("M"),
        ));
        assert_eq!(catalog.default_picture().as_deref(), Some("N"));
        let popups_only = Catalog::from_list(&list(
            json!([picture("P", "Root", json!("popup"), true)]),
            None,
        ));
        assert_eq!(popups_only.default_picture().as_deref(), Some("P"));
        let nothing = Catalog::from_list(&list(json!([]), None));
        assert!(nothing.is_empty());
        assert_eq!(nothing.default_picture(), None);
    }

    #[test]
    fn roles_read_names_and_numbers() {
        assert_eq!(role_of(&json!("MAIN")), Role::Main);
        assert_eq!(role_of(&json!(1)), Role::Popup);
        assert_eq!(role_of(&json!(7)), Role::Other);
        assert_eq!(role_of(&Value::Null), Role::Other);
    }
}
