//! Opt-in whole-file round trip of `CtrlPrjSrc.iec` and `ArithID.def` on real engineering projects.
//!
//! Nothing about the projects is committed: point `SNET_APU_ROUNDTRIP_PROJECTS` at one or more
//! project directories (separated by `;`) and run
//!
//! ```text
//! SNET_APU_ROUNDTRIP_PROJECTS="C:\proj\A;C:\proj\B" cargo test -p snet-apu --test apu_roundtrip -- --ignored --nocapture
//! ```
//!
//! For every `DataNN/apu` and `Cfg/apu` it checks that the decoded plaintext of both files
//! parses and serializes back to the same bytes (read-only: nothing is written), that the
//! vendor container re-encodes to the same bytes, that the record 6 counters equal the
//! `ArithID.def` header, and that the maps are written in the editor's hash order
//! (bucket `(key >> 4) % 17` ascending). Without the variable the test passes without doing
//! anything.

use snet_apu::arithdef::{bucket, ArithDef};
use snet_apu::crud::verify_round_trip;
use snet_protocol::{blackbox::reencode_project_file_resized, decode_project_file};
use std::{fs, path::PathBuf};

fn ascending(keys: &[u32]) -> bool {
    keys.windows(2).all(|w| bucket(w[0]) <= bucket(w[1]))
}

#[test]
#[ignore = "needs SNET_APU_ROUNDTRIP_PROJECTS (local engineering projects, never committed)"]
fn real_projects_round_trip() {
    let Ok(list) = std::env::var("SNET_APU_ROUNDTRIP_PROJECTS") else {
        eprintln!("skipping: SNET_APU_ROUNDTRIP_PROJECTS is not set");
        return;
    };
    let mut checked = 0;
    for root in list.split(';').filter(|s| !s.trim().is_empty()) {
        let root = PathBuf::from(root.trim());
        let mut dirs: Vec<PathBuf> = fs::read_dir(&root)
            .expect("read project directory")
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "Cfg" || n.starts_with("Data"))
            })
            .collect();
        dirs.sort();
        for dir in dirs {
            let apu = dir.join("apu");
            let (Ok(iec_file), Ok(arith_file)) = (
                fs::read(apu.join("CtrlPrjSrc.iec")),
                fs::read(apu.join("ArithID.def")),
            ) else {
                continue;
            };
            let plain = decode_project_file(&iec_file).expect("decode CtrlPrjSrc.iec");
            let report = verify_round_trip(&plain, &arith_file).expect("round trip");
            // The vendor container: decode, re-encode with the same plaintext, same bytes.
            let again = reencode_project_file_resized(&iec_file, &plain).expect("re-encode");
            assert_eq!(
                again,
                iec_file,
                "{}: container re-encode differs",
                apu.display()
            );

            let def = ArithDef::parse(&arith_file).unwrap();
            let task_keys: Vec<u32> = def.task_units.iter().map(|l| l.key).collect();
            let section_keys: Vec<u32> = def.sections.iter().map(|s| s.pou).collect();
            let task_ok = ascending(&task_keys);
            let section_ok = ascending(&section_keys);
            let block_ok = def
                .sections
                .iter()
                .all(|s| ascending(&s.blocks.iter().map(|b| b.key).collect::<Vec<_>>()));
            println!(
                "{}: iec {} B / {} records, arith {} B ({} sections, {} expansions), {} programs, {} subprograms; hash order: tasks {task_ok}, sections {section_ok}, blocks {block_ok}",
                apu.display(),
                report.iec_bytes,
                report.iec_records,
                report.arith_bytes,
                report.arith_sections,
                report.arith_expansions,
                report.programs,
                report.function_blocks
            );
            checked += 1;
        }
    }
    assert!(
        checked > 0,
        "no apu directory found under the given projects"
    );
}

/// Run the structure and block operations on in-memory copies of every station found; nothing is
/// written. Each result must still parse, round-trip as a whole file, and keep record 6 and
/// `ArithID.def` in step.
#[test]
#[ignore = "needs SNET_APU_ROUNDTRIP_PROJECTS (local engineering projects, never committed)"]
fn operations_on_real_projects_keep_the_files_consistent() {
    use snet_apu::crud::{apply_structure, Scope, StructureSpec};
    use snet_apu::iec::parse_document;
    use snet_apu::modify::{apply_edit, EditSpec};
    use std::collections::HashMap;

    let Ok(list) = std::env::var("SNET_APU_ROUNDTRIP_PROJECTS") else {
        eprintln!("skipping: SNET_APU_ROUNDTRIP_PROJECTS is not set");
        return;
    };
    for root in list.split(';').filter(|s| !s.trim().is_empty()) {
        let apu = PathBuf::from(root.trim()).join("Data01").join("apu");
        let (Ok(iec_file), Ok(arith)) = (
            fs::read(apu.join("CtrlPrjSrc.iec")),
            fs::read(apu.join("ArithID.def")),
        ) else {
            continue;
        };
        let plain = decode_project_file(&iec_file).unwrap();
        let doc = parse_document(&plain).unwrap();
        let programs: Vec<_> = doc
            .pous
            .iter()
            .filter(|p| p.kind == snet_apu::ApuPouKind::Program)
            .collect();
        let first = programs.first().expect("a program").name.clone();
        let last = programs.last().expect("a program").name.clone();
        let check = |label: &str, plain: &[u8], arith: &[u8]| {
            verify_round_trip(plain, arith).unwrap_or_else(|e| panic!("{label}: {e}"));
            parse_document(plain).unwrap_or_else(|e| panic!("{label}: {e}"));
            let def = ArithDef::parse(arith).unwrap();
            let doc = parse_document(plain).unwrap();
            let c = doc.configuration.as_ref().unwrap();
            assert_eq!(
                (c.arith_id_count, c.arith_entry_count),
                (def.version_id(), def.opt_version_id()),
                "{label}: counters"
            );
            println!(
                "{label}: ok, counters ({}, {})",
                def.version_id(),
                def.opt_version_id()
            );
        };
        let structure = |ops: serde_json::Value| -> (Vec<u8>, Vec<u8>) {
            let spec: StructureSpec =
                serde_json::from_value(serde_json::json!({ "ops": ops })).unwrap();
            let outcome = apply_structure(&plain, &arith, Scope::Station, &spec).unwrap();
            (outcome.plain, outcome.arith)
        };
        let (p, a) = structure(serde_json::json!([{"op": "delete_program", "name": last}]));
        check("delete_program", &p, &a);
        let (p, a) =
            structure(serde_json::json!([{"op": "rename_pou", "from": first, "to": "Zz_renamed"}]));
        check("rename_pou", &p, &a);
        let (p, a) =
            structure(serde_json::json!([{"op": "move_program", "name": last, "to_index": 0}]));
        check("move_program", &p, &a);
        // Subprograms with instances must be refused; without, deletable.
        let mut deletable = 0;
        for fb in doc
            .pous
            .iter()
            .filter(|p| p.kind == snet_apu::ApuPouKind::FunctionBlock)
        {
            let spec: StructureSpec = serde_json::from_value(serde_json::json!({
                "ops": [{"op": "delete_subprogram", "name": fb.name}]
            }))
            .unwrap();
            match apply_structure(&plain, &arith, Scope::Station, &spec) {
                Ok(o) => {
                    deletable += 1;
                    check("delete_subprogram", &o.plain, &o.arith);
                }
                Err(e) => println!("delete_subprogram {}: refused ({e:#})", fb.name),
            }
        }
        println!("{deletable} subprogram(s) deletable");
        // Deleting a program that holds instances releases their expansions.
        for p in &programs {
            if p.blocks.iter().any(|b| b.instance_number.is_some()) {
                let (np, na) =
                    structure(serde_json::json!([{"op": "delete_program", "name": p.name}]));
                let before = ArithDef::parse(&arith)
                    .unwrap()
                    .expansions
                    .map_or(0, |e| e.len());
                let after = ArithDef::parse(&na)
                    .unwrap()
                    .expansions
                    .map_or(0, |e| e.len());
                println!(
                    "delete_program {} (instances): expansions {before} -> {after}",
                    p.name
                );
                check("delete_program with instances", &np, &na);
                break;
            }
        }
        // Block-level operations on the first program that has blocks and links.
        let edit = |ops: serde_json::Value, pou: &str| -> (Vec<u8>, Vec<u8>) {
            let spec: EditSpec =
                serde_json::from_value(serde_json::json!({ "pou": pou, "ops": ops })).unwrap();
            let outcome = apply_edit(&plain, &arith, &HashMap::new(), &spec).unwrap();
            (outcome.plain, outcome.arith)
        };
        let busy = programs
            .iter()
            .max_by_key(|p| p.links.len())
            .expect("a program");
        let link = busy.links.first().expect("a link");
        let (p, a) = edit(
            serde_json::json!([{"op": "unlink", "to": {"block": link.target_block, "pin": u32::from(link.target_pin) + 1}}]),
            &busy.name,
        );
        check("unlink", &p, &a);
        let victim = busy
            .blocks
            .iter()
            .find(|b| b.instance_number.is_none())
            .unwrap();
        let (p, a) = edit(
            serde_json::json!([{"op": "delete_block", "block": victim.index}]),
            &busy.name,
        );
        check("delete_block", &p, &a);
        if let Some(instance) = busy.blocks.iter().find(|b| b.instance_number.is_some()) {
            let (p, a) = edit(
                serde_json::json!([{"op": "delete_block", "block": instance.index}]),
                &busy.name,
            );
            check("delete_block (instance)", &p, &a);
        }
        let (p, a) = edit(
            serde_json::json!([{"op": "set_cycle", "cycles": 20}]),
            &busy.name,
        );
        check("set_cycle", &p, &a);
        let to = busy.blocks.len() - 1;
        let (p, a) = edit(
            serde_json::json!([{"op": "set_block_order", "block": busy.blocks[0].index, "position": to, "manual": true}]),
            &busy.name,
        );
        check("set_block_order", &p, &a);
    }
}
