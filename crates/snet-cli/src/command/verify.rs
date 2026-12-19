//! Keep the existing edit report on stdout. Post-write checks go to stderr.
use super::*;
use crate::args::SnetHistoryCommand;

pub(super) struct CopyCheck {
    source: Option<PathBuf>,
    copy: PathBuf,
    system: Option<PathBuf>,
}

impl CopyCheck {
    pub(super) fn for_command(command: &SnetCommand) -> Option<Self> {
        use SnetApuCommand as A;
        use SnetProjectCommand as P;
        let (source, copy, system) = match command {
            SnetCommand::Project(args) => match &args.command {
                P::New { to, .. } => (None, to, None),
                P::EditPoints {
                    directory,
                    to,
                    system_dir,
                    ..
                } => (Some(directory), to, system_dir.clone()),
                P::Remap { directory, to, .. }
                | P::SetRange { directory, to, .. }
                | P::Station { directory, to, .. }
                | P::HardwareEdit { directory, to, .. }
                | P::SetProjectId { directory, to, .. }
                | P::SetSnetAddress { directory, to, .. } => (Some(directory), to, None),
                // Batch verifies the final staged copy before publication.
                _ => return None,
            },
            SnetCommand::Apu(args) => match &args.command {
                A::AddBlocks {
                    directory,
                    to,
                    system_dir,
                    ..
                }
                | A::Subprogram {
                    directory,
                    to,
                    system_dir,
                    ..
                } => (Some(directory), to, system_dir.clone()),
                A::Edit { directory, to, .. }
                | A::Structure { directory, to, .. }
                | A::AddProgram { directory, to, .. }
                | A::ProgramGroup { directory, to, .. }
                | A::Activate { directory, to, .. } => (Some(directory), to, None),
                _ => return None,
            },
            SnetCommand::Pic(args) => match &args.command {
                SnetPicCommand::Edit { project, to, .. } => (Some(project), to, None),
                _ => return None,
            },
            SnetCommand::History(args) => match &args.command {
                SnetHistoryCommand::ConfigEdit { project, to, .. } => (Some(project), to, None),
                _ => return None,
            },
            _ => return None,
        };
        Some(Self {
            source: source.cloned(),
            copy: copy.clone()?,
            system: system.or_else(snet_engineering::algorithms::model::default_system_dir),
        })
    }

    pub(super) fn run(self, output: OutputFormat) -> Result<()> {
        let report = snet_engineering::verification::verify(
            self.source.as_deref(),
            &self.copy,
            self.system.as_deref(),
        )
        .map_err(anyhow::Error::msg)?;
        match output {
            OutputFormat::Json => eprintln!("{}", json!({"verification":report})),
            OutputFormat::Text => {
                eprintln!(
                    "Verification {} ({} changed files)",
                    report["status"], report["changed_files"]
                );
                for check in report["checks"].as_array().unwrap() {
                    eprintln!("  {}  {}", check["kind"], check["status"]);
                    if check["status"] != "pass" {
                        eprintln!("    {}", check["detail"]);
                    }
                }
            }
        }
        anyhow::ensure!(
            report["status"] != "fail",
            "verification failed; keep the copy for diagnosis only"
        );
        Ok(())
    }
}
