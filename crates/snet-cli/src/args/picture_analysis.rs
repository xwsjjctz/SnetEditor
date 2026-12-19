use super::{ClapArgs, PathBuf, Subcommand, ValueEnum};

#[derive(Clone, Copy, ValueEnum)]
pub enum LayoutMode {
    Left,
    CenterX,
    Right,
    Top,
    CenterY,
    Bottom,
    DistributeX,
    DistributeY,
}
use std::num::NonZeroUsize;

#[derive(ClapArgs)]
pub struct Survey {
    pub project: PathBuf,
    /// Limit the survey to this picture key, e.g. Data63/P_MAIN.
    #[arg(long)]
    pub picture: Option<String>,
}

#[derive(ClapArgs)]
pub struct Templates {
    #[command(flatten)]
    pub scope: Survey,
    /// Minimum number of occurrences, including the first.
    #[arg(long, default_value = "2")]
    pub min_count: NonZeroUsize,
    /// Include individual parts inside a composite or gallery instance.
    #[arg(long)]
    pub include_parts: bool,
}

#[derive(Subcommand)]
pub enum AnalysisCommand {
    /// Suggest move operations only. Align to the first selected ID or equalize gaps between fixed ends.
    Layout {
        #[command(flatten)]
        source: super::picture_scene::PictureSource,
        /// Comma-separated disjoint numeric instance IDs.
        #[arg(long, value_delimiter = ',', required = true)]
        objects: Vec<u32>,
        #[arg(long, value_enum)]
        mode: LayoutMode,
    },
    /// Discover repeated normalized geometry, not equipment identities. Most frequent first.
    Patterns {
        #[command(flatten)]
        templates: Templates,
        /// Maximum example locations per pattern. Counts always cover the entire scope.
        #[arg(long, default_value = "3")]
        examples: NonZeroUsize,
    },
    /// Match one unique instance against normalized shapes across this project, including parts.
    Similar {
        project: PathBuf,
        /// Source picture key, e.g. Data63/P_MAIN.
        #[arg(long)]
        picture: String,
        /// Source instance ID. Ambiguous IDs are rejected.
        #[arg(long)]
        object: u32,
        /// Restrict search to the source picture.
        #[arg(long)]
        same_picture: bool,
    },
    /// Export a new SVG with one example per normalized pattern.
    Atlas {
        #[command(flatten)]
        templates: Templates,
        /// Maximum number of most frequent patterns to draw.
        #[arg(long, default_value = "48")]
        limit: NonZeroUsize,
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare link and event slots across instances of a pattern from pic patterns.
    Bindings {
        #[command(flatten)]
        scope: Survey,
        #[arg(long)]
        pattern: String,
        /// Match the scope used for pic patterns --include-parts.
        #[arg(long)]
        include_parts: bool,
    },
    /// Report observed interactions and color mappings, without assigning state meanings.
    Conventions(Survey),
    /// Find candidate equipment by binding and interaction evidence, never by color or naming alone.
    Devices(Survey),
    /// Compare the same picture key in two snapshots. No edits, no action execution.
    Diff {
        baseline: PathBuf,
        project: PathBuf,
        #[arg(long)]
        picture: String,
        /// Optional new side-by-side HTML report.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}
