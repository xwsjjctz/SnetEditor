//! Operations on a server-selected workspace. Only the caller supplies filesystem paths.
use crate::{
    algorithms::{model, scene::Scene, sim},
    hardware, history_config as history, picture_admin as pictures, points,
    project::{load::load_snapshot, ops},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use snet_apu::{crud, modify};
use snet_protocol::{
    io_config::HardwareOp,
    project_points::{edit_points_with_units, PointsSpec},
    UnitCatalog,
};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub system: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Batch {
        steps: Vec<Value>,
        #[serde(default)]
        old_tags: Vec<String>,
    },
    New {
        name: String,
        #[serde(default)]
        comment: String,
    },
    Station {
        action: ops::StationAction,
    },
    Points {
        station: String,
        spec: PointsSpec,
    },
    Hardware {
        station: String,
        ops: Vec<HardwareOp>,
    },
    Program {
        station: String,
        spec: modify::EditSpec,
    },
    Structure {
        station: String,
        spec: crud::StructureSpec,
    },
    Pictures {
        ops: Vec<pictures::model::PicOp>,
    },
    History {
        steps: Vec<history::model::Step>,
    },
}

fn encode(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn report(value: impl Serialize) -> Result<Value, String> {
    let mut result = encode(value)?;
    if let Some(obj) = result.as_object_mut() {
        obj.remove("source");
        obj.remove("output");
    }
    Ok(result)
}

fn station_dir(name: &str, library: bool) -> Result<&str, String> {
    if (library && name == "Cfg")
        || name.strip_prefix("Data").is_some_and(|n| {
            n.len() == 2
                && n.bytes().all(|c| c.is_ascii_digit())
                && matches!(n.parse::<u8>(), Ok(1..=63))
        })
    {
        Ok(name)
    } else {
        Err("invalid station".into())
    }
}

impl Workspace {
    pub fn inspect(
        &self,
        resource: &str,
        station: Option<&str>,
        pou: Option<&str>,
    ) -> Result<Value, String> {
        let root = &self.root;
        match resource {
            "projects" => {
                let c = load_snapshot(root)?.config;
                Ok(
                    json!({"id":c.project_id_hex,"name":c.name,"comment":c.comment,"revision":c.save_counter,"stations":c.stations}),
                )
            }
            "checks" => {
                let s = load_snapshot(root)?;
                Ok(json!({"overall":s.overall(),"checks":s.health}))
            }
            "points" => encode(points::model::load(root)?),
            "hardware" => encode(hardware::model::load_project(root)?),
            "pictures" => encode(pictures::work::load(root.clone())?),
            "history" => encode(history::work::load(root.clone())?),
            "programs" => {
                let loaded = self.algorithms()?;
                let datasets: Vec<_> = loaded.datasets.iter().map(|d| {
                    let pous: Vec<_> = d.document.pous.iter().map(|p| {
                        json!({"name": p.name, "kind": p.kind, "summary": model::pou_summary(p)})
                    }).collect();
                    json!({"station": d.data_directory, "pous": pous, "lint": d.lint, "checks": d.checks})
                }).collect();
                Ok(json!({"datasets":datasets,"notes":loaded.notes,"library":loaded.library_note}))
            }
            "fbd" => {
                let loaded = self.algorithms()?;
                let d = loaded
                    .datasets
                    .iter()
                    .find(|d| Some(d.data_directory.as_str()) == station)
                    .ok_or("unknown station")?;
                let p = d
                    .document
                    .pous
                    .iter()
                    .find(|p| Some(p.name.as_str()) == pou)
                    .ok_or("unknown POU")?;
                let facts: Vec<_> = p
                    .blocks
                    .iter()
                    .map(|b| model::block_facts(d, p, b, &loaded.tag_entries))
                    .collect();
                Ok(
                    json!({"pou":p,"scene":Scene::build(&d.document,p,&loaded.tag_entries),"facts":facts}),
                )
            }
            _ => Err("unknown resource".into()),
        }
    }

    fn algorithms(&self) -> Result<model::Loaded, String> {
        model::load(&self.root, self.system.as_deref())
    }

    pub fn simulate(&self, station: &str, form: &sim::SimForm) -> Result<Value, String> {
        let loaded = self.algorithms()?;
        let index = loaded
            .datasets
            .iter()
            .position(|d| d.data_directory == station && !d.is_library())
            .ok_or("unknown station")?;
        encode(sim::run(&loaded, index, form)?)
    }

    /// None previews. Some requires a new destination outside the original project.
    pub fn change(&self, change: Change, output: Option<&Path>) -> Result<Value, String> {
        let Some(out) = output else {
            return self.apply(change, None);
        };
        if matches!(change, Change::Batch { .. }) {
            return self.apply(change, output);
        }
        let before = (!matches!(change, Change::New { .. })).then_some(self.root.as_path());
        let detail = self.apply(change, output)?;
        let verification = crate::verification::verify(before, out, self.system.as_deref())?;
        Ok(json!({"result":detail,"verification":verification}))
    }

    // Batch intermediates may be incomplete. Check only the finished copy.
    pub(crate) fn apply(&self, change: Change, output: Option<&Path>) -> Result<Value, String> {
        let root = &self.root;
        if let Some(dst) = output {
            if dst.exists() || dst.starts_with(root) {
                return Err("invalid export destination".into());
            }
        }
        let target = output.unwrap_or_else(|| Path::new("preview"));
        match change {
            Change::Batch { steps, old_tags } => {
                let batch = crate::batch::prepare(self, steps, old_tags)?;
                if let Some(out) = output {
                    batch.publish(out)?;
                }
                Ok(batch.report)
            }
            Change::New { name, comment } => {
                let plan = ops::plan_new(
                    &ops::NewProject {
                        name,
                        comment,
                        template: None,
                    },
                    target,
                )?;
                if let Some(out) = output {
                    ops::write_plan(&plan, None, out)?;
                }
                encode(ops::plan_lines(&plan))
            }
            Change::Station { action } => {
                let plan = ops::plan_station_action(root, &action, target)?;
                if let Some(out) = output {
                    ops::write_plan(&plan, Some(root), out)?;
                }
                encode(ops::plan_lines(&plan))
            }
            Change::Points { station, spec } => {
                let station = station_dir(&station, false)?;
                let units = self
                    .system
                    .as_ref()
                    .map(|p| p.join("unit_0.ut"))
                    .filter(|p| p.is_file())
                    .map(|p| {
                        UnitCatalog::parse_ini(&std::fs::read(p).map_err(|e| e.to_string())?)
                            .map_err(|e| e.to_string())
                    })
                    .transpose()?;
                report(
                    edit_points_with_units(root, station, &spec, output, units.as_ref())
                        .map_err(|e| e.to_string())?,
                )
            }
            Change::Hardware { station, ops } => {
                if ops.len() > 32 {
                    return Err("too many hardware operations".into());
                }
                hardware::model::run_chain(
                    root,
                    station_dir(&station, false)?,
                    &ops,
                    output,
                    &hardware::model::scratch_dir(),
                )?
                .into_iter()
                .map(report)
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
            }
            Change::Program { station, spec } => report(
                modify::edit_program(root, station_dir(&station, true)?, &spec, output)
                    .map_err(|e| e.to_string())?,
            ),
            Change::Structure { station, spec } => report(
                crud::edit_structure(root, station_dir(&station, true)?, &spec, output)
                    .map_err(|e| e.to_string())?,
            ),
            Change::Pictures { ops } => {
                if ops.is_empty() {
                    return Err("empty picture change".into());
                }
                if let Some(out) = output {
                    let r = pictures::work::write_copy(root.clone(), ops, out.into())?;
                    Ok(json!({"written":r.files,"deleted":r.deleted,"warnings":r.warnings}))
                } else {
                    encode(pictures::work::replay(root.clone(), ops, None)?)
                }
            }
            Change::History { steps } => {
                if steps.is_empty() {
                    return Err("empty history change".into());
                }
                let data = history::work::load(root.clone())?;
                if let Some(out) = output {
                    let r = history::work::write_copy(root.clone(), data.data, steps, out.into())?;
                    Ok(json!({"written":r.files,"warnings":r.warnings}))
                } else {
                    encode(history::work::replay(
                        root.clone(),
                        data.data,
                        data.catalog,
                        steps,
                    )?)
                }
            }
        }
    }
}
