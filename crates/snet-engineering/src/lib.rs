//! Framework-independent offline engineering services.
pub mod project {
    pub mod load;
    pub mod ops;
}
pub mod points {
    pub mod edits;
    pub mod model;
}
pub mod hardware {
    pub mod model;
}
pub mod history_config {
    pub mod model;
    pub mod work;
}
pub mod picture_admin {
    pub mod actions;
    pub mod model;
    pub mod work;
}
pub mod algorithms {
    pub mod model;
    pub mod scene;
    pub mod sim;
}

pub mod batch;
pub mod comparison;
pub mod history_analysis;
pub mod index;
mod integrity;
pub mod observations;
pub mod picture_analysis;
pub mod picture_index;
pub mod picture_scene;
mod residuals;
pub mod service;
pub mod trend;
pub mod verification;
pub mod versions;
