use super::{ClapArgs, IndexSource, PathBuf, Subcommand, ValueEnum};
use clap::ArgGroup;

#[derive(ClapArgs)]
pub struct PictureSource {
    pub project: PathBuf,
    /// Picture key from pic find, e.g. Data63/P_MAIN.
    #[arg(long)]
    pub picture: String,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum SelectMode {
    Contained,
    Intersects,
    Center,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Labels {
    Object,
    Group,
    Event,
    Link,
}

#[derive(ClapArgs)]
#[command(group(ArgGroup::new("focus").required(true).args(["at", "object", "tag"])))]
pub struct ContextArgs {
    #[command(flatten)]
    pub source: IndexSource,
    /// Picture key, e.g. Data63/P_MAIN.
    #[arg(long)]
    pub picture: String,
    /// Focus on the topmost hit; inspect all candidates with pic hit.
    #[arg(long, value_name="X,Y", value_parser=point, allow_hyphen_values=true)]
    pub at: Option<[f64; 2]>,
    /// Unique instance id.
    #[arg(long)]
    pub object: Option<u32>,
    /// Project tag or device family, as in pic find.
    #[arg(long)]
    pub tag: Option<String>,
    /// Pixel margin around each focus object for nearby geometry.
    #[arg(long, default_value="60", value_parser=distance)]
    pub radius: f64,
}

#[derive(Subcommand)]
pub enum SceneCommand {
    /// Read the object tree in paint order with paths, pixel bounds, links and actions.
    Scene {
        #[command(flatten)]
        source: PictureSource,
        /// Limit to objects intersecting this region in picture pixels.
        #[arg(long, value_name="X,Y,W,H", value_parser=rectangle, allow_hyphen_values=true)]
        region: Option<[f64; 4]>,
    },
    /// List spatial hits in front-to-back order (static geometry, not live visibility).
    Hit {
        #[command(flatten)]
        source: PictureSource,
        #[arg(long, value_name="X,Y", value_parser=point, allow_hyphen_values=true)]
        at: [f64; 2],
        #[arg(long, default_value="3", value_parser=distance)]
        tolerance: f64,
    },
    /// Select objects by a rectangle in picture pixels. No edits or automatic grouping.
    Select {
        #[command(flatten)]
        source: PictureSource,
        #[arg(long, value_name="X,Y,W,H", value_parser=rectangle, allow_hyphen_values=true)]
        rect: [f64; 4],
        #[arg(long, value_enum, default_value = "contained")]
        mode: SelectMode,
    },
    /// Write a new numbered SVG and list corresponding objects. Never overwrites a file.
    Annotate {
        #[command(flatten)]
        source: PictureSource,
        #[arg(long, value_enum, default_value = "object")]
        labels: Labels,
        /// Annotate only objects intersecting this region, keeping the full canvas.
        #[arg(long, value_name="X,Y,W,H", value_parser=rectangle, allow_hyphen_values=true)]
        region: Option<[f64; 4]>,
        #[arg(long)]
        out: PathBuf,
    },
    /// Inspect focus objects, relatives, nearby geometry and indexed project references.
    Context(ContextArgs),
}

fn finite(s: &str) -> Result<f64, String> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| "expected a finite number".into())
}

pub(super) fn distance(s: &str) -> Result<f64, String> {
    let d = finite(s)?;
    if d < 0.0 {
        return Err("distance must be non-negative".into());
    }
    Ok(d)
}

fn coordinates<const N: usize>(s: &str) -> Result<[f64; N], String> {
    s.split(',')
        .map(finite)
        .collect::<Result<Vec<_>, _>>()?
        .try_into()
        .map_err(|_| format!("expected {N} comma-separated numbers"))
}

fn point(s: &str) -> Result<[f64; 2], String> {
    coordinates(s)
}

fn rectangle(s: &str) -> Result<[f64; 4], String> {
    let [x, y, w, h] = coordinates(s)?;
    if w <= 0.0 || h <= 0.0 || !(x + w).is_finite() || !(y + h).is_finite() {
        return Err("rectangle must have positive dimensions and finite edges".into());
    }
    Ok([x, y, w, h])
}
