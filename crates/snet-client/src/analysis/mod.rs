//! Framework-independent HMI data processing.
pub mod alarms {
    pub mod rules;
}
pub mod diagnostics {
    pub mod data;
}
pub mod events {
    pub mod model;
}
pub mod faceplates {
    pub mod model;
}
pub mod pictures {
    pub mod catalog;
    pub mod draft;
    pub mod dynamic;
    pub mod model;
    pub mod scene;
}
pub mod tags {
    pub mod model;
}
pub mod trends {
    pub mod model;
}
