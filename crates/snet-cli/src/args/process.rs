//! Offline evidence and previews. No connection to a running station is required.
use super::{
    picture_scene::{distance, PictureSource},
    ClapArgs, PathBuf, Subcommand,
};

#[derive(ClapArgs)]
pub struct PipeOptions {
    /// Maximum endpoint distance in original picture pixels.
    #[arg(long, default_value="3", value_parser=distance)]
    pub tolerance: f64,
    /// Include ordinary lines as candidates, not only line style 10. May include decoration.
    #[arg(long)]
    pub include_plain: bool,
}

#[derive(Subcommand)]
pub enum PictureTools {
    /// Inspect pipe endpoint contacts and crossings. No automatic flow direction.
    Topology {
        #[command(flatten)]
        source: PictureSource,
        #[command(flatten)]
        pipes: PipeOptions,
    },
    /// Suggest possible local companions for ungrouped bound or interactive objects.
    Clusters {
        #[command(flatten)]
        source: PictureSource,
        #[arg(long, default_value="48", value_parser=distance)]
        radius: f64,
    },
    /// Evaluate hypothetical states offline. Does not run actions or send point values.
    Preview {
        #[command(flatten)]
        source: PictureSource,
        /// JSON with scenarios (name and points map per case).
        #[arg(long, value_name = "JSON")]
        scenarios: PathBuf,
        /// Optional new local HTML outside the project.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Extract or review a source-bound drawing template. Does not clone or change objects.
    #[command(subcommand)]
    Template(TemplateCommand),
}

#[derive(Subcommand)]
pub enum TemplateCommand {
    /// Describe one instance and its configurable slots. Export to a new JSON outside the project.
    Extract {
        #[command(flatten)]
        source: PictureSource,
        #[arg(long)]
        object: u32,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Check a previously extracted template and propose same-picture substitutions only.
    Plan {
        project: PathBuf,
        #[arg(long)]
        template: PathBuf,
        /// JSON with dx, dy and values keyed by template slot.
        #[arg(long)]
        params: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum ProcessCommand {
    /// Connect picture evidence, point definitions, control logic and candidate geometry.
    Graph {
        project: PathBuf,
        #[arg(long)]
        system_dir: Option<PathBuf>,
        /// Focus on this picture and instance. Follows links across pictures.
        #[arg(long, requires = "object")]
        picture: Option<String>,
        #[arg(long, requires = "picture")]
        object: Option<u32>,
        /// Undirected neighborhood radius for focus selection (does not reverse edges).
        #[arg(long, default_value_t=2, value_parser=clap::value_parser!(u8).range(0..=12))]
        depth: u8,
        /// Exclude all inferred spatial edges from both traversal and results.
        #[arg(long)]
        no_candidates: bool,
        #[command(flatten)]
        pipes: PipeOptions,
        #[arg(long, default_value="48", value_parser=distance)]
        radius: f64,
        /// Optional user-maintained file created with process knowledge init.
        #[arg(long)]
        knowledge: Option<PathBuf>,
        /// Optional new DOT file outside the project; dashed edges are candidates.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Maintain separate, version-checked human annotations.
    #[command(subcommand)]
    Knowledge(KnowledgeCommand),
}

#[derive(Subcommand)]
pub enum KnowledgeCommand {
    /// Create an empty local confirmation document, never in the project or over an existing file.
    Init {
        project: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Recheck annotations against the current project. Rejected entries cause a failing exit code.
    Check {
        project: PathBuf,
        #[arg(long)]
        knowledge: PathBuf,
    },
}
