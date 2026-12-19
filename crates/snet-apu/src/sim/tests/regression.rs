use super::*;

#[test]
fn wire_takes_precedence_over_a_stale_record_pin() {
    let tags = regression_tags();
    let producer = block(1, MOVE, vec![en(), pt(1)], vec![out_open()]);
    let consumer = block(2, MOVE, vec![en(), pt(901)], vec![out_pt(3)]);
    let d = doc(vec![producer, consumer], vec![link(1, 1, 0, 2, 1)], 2);
    let ctx = regression_ctx(&d, &tags);
    let generated = crate::regression::generate(&ctx, "Data01", &d.pous[0], 10).unwrap();
    assert_eq!(
        generated.spec["snet_baseline"]["interface"]["inputs"],
        serde_json::json!(["first"])
    );
    assert!(generated.spec["tests"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["expect"][0]["equals"] == 80.0));
}
fn regression_tags() -> TagMap {
    ["first", "other", "result"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            (
                i as u32 + 1,
                TagInfo {
                    tag: name.to_owned(),
                    comment: String::new(),
                    engineering_low: Some(-20.),
                    engineering_high: Some(80.),
                },
            )
        })
        .collect()
}

fn regression_ctx<'a>(document: &'a ApuDocument, tags: &'a TagMap) -> crate::spec::SpecContext<'a> {
    crate::spec::SpecContext {
        document,
        tags,
        units: None,
        base_cycle_ms: 50,
        defaults: vec![],
    }
}

#[test]
fn generated_truth_table_replays_only_exact_program_and_detects_logic_changes() {
    let tags = regression_tags();
    let gate = block(
        1,
        AND6,
        vec![en(), pt(1), pt(2), open(), open(), open(), open()],
        vec![out_pt(3)],
    );
    let mut d = doc(vec![gate], vec![], 2);
    let mut sibling = d.pous[0].clone();
    sibling.name = "P_EXTRA".into();
    sibling.blocks[0].type_id = 999999;
    d.pous.push(sibling);
    let ctx = regression_ctx(&d, &tags);
    let baseline = crate::regression::generate(&ctx, "Data37", &d.pous[0], 32).unwrap();
    let spec = &baseline.spec;
    assert_eq!(spec["tests"].as_array().unwrap().len(), 5);
    assert_eq!(
        *spec,
        crate::regression::generate(&ctx, "Data37", &d.pous[0], 32)
            .unwrap()
            .spec
    );
    assert!(crate::spec::run_spec(&ctx, spec, None)
        .unwrap()
        .iter()
        .all(|o| o.passed));
    d.pous[0].blocks[0].type_id = OR6;
    let changed = crate::spec::run_spec(&regression_ctx(&d, &tags), spec, None).unwrap();
    assert!(changed.iter().any(|o| !o.passed));
    d.pous[0].cycle = Some(3);
    assert!(crate::spec::run_spec(&regression_ctx(&d, &tags), spec, None).is_err());
    d.pous[0].cycle = Some(2);
    d.pous[0].blocks[0].type_id = 999999;
    let ctx = regression_ctx(&d, &tags);
    assert!(crate::regression::generate(&ctx, "Data37", &d.pous[0], 32).is_err());
    assert!(crate::spec::run_spec(&ctx, spec, None).is_err());
}

#[test]
fn generated_comparator_probes_threshold_and_engineering_range() {
    let tags = regression_tags();
    let cmp = block(
        1,
        CMPR,
        vec![en(), pt(1), cst(13.)],
        vec![out_pt(3), out_open(), out_open(), out_open(), out_open()],
    );
    let d = doc(vec![cmp], vec![], 1);
    let ctx = regression_ctx(&d, &tags);
    let gen = crate::regression::generate(&ctx, "Data03", &d.pous[0], 32).unwrap();
    let tests = gen.spec["tests"].as_array().unwrap();
    let seen = |v: f64| tests.iter().any(|t| t["set"]["first"] == v);
    assert!(seen(-20.) && seen(80.) && seen(13.));
    assert!(tests.iter().any(|t| t["set"]["first"]
        .as_f64()
        .is_some_and(|v| v > 13. && v < 13.1)));
    assert!(tests.iter().any(|t| t["set"]["first"]
        .as_f64()
        .is_some_and(|v| v < 13. && v > 12.9)));
    let small = crate::regression::generate(&ctx, "Data03", &d.pous[0], 3).unwrap();
    assert_eq!(small.spec["tests"].as_array().unwrap().len(), 3);
}

#[test]
fn generated_timer_samples_follow_period_and_reset() {
    let tags = regression_tags();
    let timer = block(
        1,
        TON,
        vec![en(), pt(1), cst(3.)],
        vec![out_pt(3), out_open()],
    );
    let d = doc(vec![timer], vec![], 4);
    let ctx = regression_ctx(&d, &tags);
    let gen = crate::regression::generate(&ctx, "Data02", &d.pous[0], 32).unwrap();
    let pulse = &gen.spec["tests"][2]["expect"];
    assert_eq!(pulse[2]["equals"], 0.);
    assert_eq!(pulse[3]["at"], "600ms");
    assert_eq!(pulse[3]["equals"], 1.);
    assert_eq!(pulse[5]["equals"], 0.);
}

#[test]
fn no_generated_cases_for_ambiguous_tags_or_unwritten_outputs() {
    let mut tags = regression_tags();
    let gate = block(
        1,
        AND6,
        vec![cst(0.), pt(1), pt(2), open(), open(), open(), open()],
        vec![out_pt(3)],
    );
    let mut d = doc(vec![gate], vec![], 1);
    let attempt = |doc: &ApuDocument, tags: &TagMap| {
        crate::regression::generate(&regression_ctx(doc, tags), "Data06", &doc.pous[0], 32)
    };
    assert!(attempt(&d, &tags).is_err());
    d.pous[0].blocks[0].inputs[0] = en();
    tags.get_mut(&2).unwrap().tag = "FIRST".into();
    assert!(attempt(&d, &tags).is_err());
    tags.remove(&2);
    assert!(attempt(&d, &tags).is_err());
}
