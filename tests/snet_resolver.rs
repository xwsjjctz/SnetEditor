//! Exercise the PowerShell selector with synthetic versions and the current test build.
//! No snet binary from the developer's environment participates in selection.
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
};

const BASE: &[&str] = &[
    "trace",
    "project.audit",
    "pic.find",
    "history.quality",
    "pid.analyze",
    "motor.diagnose",
    "capture.summary",
    "history.plot",
    "project.snapshot",
    "project.diff",
    "project.batch",
];

struct Fixture {
    root: PathBuf,
    shell: PathBuf,
    dirs: Vec<PathBuf>,
    binary: Option<PathBuf>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Option<Self> {
        let path = env::var_os("PATH").unwrap_or_default();
        let shell = env::split_paths(&path).find_map(|dir| {
            let names: &[&str] = if cfg!(windows) {
                &["powershell.exe", "pwsh.exe"]
            } else {
                &["pwsh"]
            };
            names
                .iter()
                .map(|name| dir.join(name))
                .find(|p| p.is_file())
        });
        let Some(shell) = shell else {
            eprintln!("skipping snet resolver test: PowerShell not installed");
            return None;
        };
        let root = env::temp_dir().join(format!("snet-resolver-{}", uuid::Uuid::new_v4()));
        let scripts = root.join(".agents/skills/snet/scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::write(
            scripts.join("resolve-snet.ps1"),
            include_bytes!("../.agents/skills/snet/scripts/resolve-snet.ps1"),
        )
        .unwrap();
        Some(Self {
            root,
            shell,
            dirs: vec![],
            binary: None,
        })
    }

    fn add(&mut self, version: &str, year: u16, capabilities: &[&str]) -> PathBuf {
        let dir = self.root.join(format!("candidate-{}", self.dirs.len()));
        fs::create_dir(&dir).unwrap();
        let json = serde_json::json!({"schema_version":1,"version":version,
            "built_at":format!("{year}-01-01T00:00:00Z"),"capabilities":capabilities});
        let file = dir.join(if cfg!(windows) { "snet.cmd" } else { "snet" });
        #[cfg(windows)]
        fs::write(&file, format!("@echo off\r\necho {json}\r\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(&file, format!("#!/bin/sh\nprintf '%s\\n' '{json}'\n")).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        self.dirs.push(dir);
        file
    }

    fn run(&self, args: &str) -> Output {
        let mut ps = Command::new(&self.shell);
        ps.current_dir(&self.root)
            .env_remove("SNET_BIN")
            .env("PATH", env::join_paths(&self.dirs).unwrap())
            .args(["-NoProfile", "-NonInteractive"]);
        if let Some(path) = &self.binary {
            ps.env("SNET_BIN", path);
        }
        if cfg!(windows) {
            ps.args(["-ExecutionPolicy", "Bypass"]);
        }
        ps.arg("-Command")
            .arg(format!(
                "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); & './.agents/skills/snet/scripts/resolve-snet.ps1' {args}"
            ))
            .output()
            .unwrap()
    }

    fn chosen(&self, args: &str) -> PathBuf {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().count(), 1, "{stdout}");
        fs::canonicalize(stdout.trim()).unwrap()
    }
}

#[test]
fn current_cli_satisfies_the_skills_regression_and_picture_requirements() {
    let Some(mut f) = Fixture::new() else { return };
    f.add("9.0.0", 2026, BASE);
    let test_binary = PathBuf::from(env!("CARGO_BIN_EXE_snet"));
    f.binary = Some(test_binary.clone());
    let selected = f.chosen("-RequireCapabilities @('apu.generate-tests','apu.test','project.verify','pic.template.plan','process.graph')");
    assert_eq!(selected, test_binary.canonicalize().unwrap());
}

#[test]
fn selection_filters_before_sorting_by_version_stability_and_time() {
    let Some(mut f) = Fixture::new() else { return };
    f.add("9.0.0", 2026, &BASE[1..]); // missing a required baseline command
    f.add("1.9.9", 2026, BASE);
    f.add("1.10.0-beta", 2026, BASE);
    f.add("1.10.0", 2024, BASE);
    let latest = f.add("1.10.0", 2025, BASE);
    let mut extra = BASE.to_vec();
    extra.extend(["pic.scene", "apu.generate-tests"]);
    let compatible = f.add("1.0.0", 2023, &extra);
    assert_eq!(f.chosen(""), latest.canonicalize().unwrap());
    for arg in [
        "@('pic.scene','apu.generate-tests')",
        "'pic.scene,apu.generate-tests'",
    ] {
        assert_eq!(
            f.chosen(&format!("-RequireCapabilities {arg}")),
            compatible.canonicalize().unwrap()
        );
    }
}

#[test]
fn missing_or_blank_requirements_do_not_silently_fall_back() {
    let Some(mut f) = Fixture::new() else { return };
    f.add("1.0.0", 2024, BASE);
    for (arg, expected) in [
        ("'process.graph'", "process.graph"),
        ("'trace,,pic.find'", "empty entry"),
        ("@('trace',' ')", "empty entry"),
    ] {
        let output = f.run(&format!("-RequireCapabilities {arg}"));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && output.stdout.is_empty() && error.contains(expected),
            "{arg}: {error}"
        );
    }
}
