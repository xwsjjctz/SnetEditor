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

#[test]
fn property_bits_stay_distinct_from_the_value_and_the_remote_station() {
    let tags = regression_tags();
    let status = |attr| pt(i64::from(crate::faceplate::item_prop_info_id(attr, 6, 1)));
    let mul = block(
        1,
        ALGFX,
        vec![en(), cst(9.), pt(1), status(5)],
        vec![out_pt(3)],
    );
    let alarm = block(2, MOVE, vec![en(), status(4)], vec![out_pt(2)]);
    let d = doc(vec![mul, alarm], vec![], 1);
    let ctx = regression_ctx(&d, &tags);
    let generate = |station| crate::regression::generate(&ctx, station, &d.pous[0], 32);
    assert!(generate("Data01").is_err());
    let generated = generate("Data07").unwrap();
    let tests = generated.spec["tests"].as_array().unwrap();
    let pulse = tests.iter().find(|t| t["name"] == "status pulse").unwrap();
    assert_eq!(pulse["set"]["first"], 80.);
    assert_eq!(pulse["set"]["first.QUALITY"], 0.);
    assert_eq!(pulse["events"][0]["set"]["first.ALARM"], 1.);
    let outcomes = crate::spec::run_spec(&ctx, &generated.spec, Some("status pulse")).unwrap();
    let trace = outcomes[0].trace.as_ref().unwrap();
    let values = |name| column(trace, trace.columns.iter().position(|t| t == name).unwrap());
    assert_eq!(
        values("result"),
        vec![Some(0.), Some(80.), Some(80.), Some(0.)]
    );
    assert_eq!(
        values("other"),
        vec![Some(0.), Some(1.), Some(1.), Some(0.)]
    );
    let mut collision = tags.clone();
    collision.get_mut(&2).unwrap().tag = "First.Quality".into();
    assert!(status_tags(&collision, &d, "Data07").is_err());
    let mut missing = tags.clone();
    missing.remove(&1);
    assert!(!status_tags(&missing, &d, "Data07")
        .unwrap()
        .contains_key(&crate::faceplate::item_prop_info_id(5, 6, 1)));
}

#[test]
fn startup_feedback_is_seeded_once_and_requires_an_actual_write() {
    let tags = regression_tags();
    let hold = block(1, MOVE, vec![en(), pt(3)], vec![out_pt(3)]);
    let mut d = doc(vec![hold], vec![], 3);
    let generated =
        crate::regression::generate(&regression_ctx(&d, &tags), "Data08", &d.pous[0], 32).unwrap();
    let spec = &generated.spec;
    assert_eq!(spec["snet_baseline"]["warmup_scans"], 2);
    assert_eq!(spec["tests"][0]["expect"][0]["at"], "300ms");
    assert_eq!(spec["tests"][0]["expect"][0]["equals"], 0.);
    assert_eq!(spec["tests"][1]["expect"][0]["equals"], 1.);
    d.pous[0].blocks[0].inputs[0] = cst(0.);
    let ctx = regression_ctx(&d, &tags);
    assert!(crate::spec::run_spec(&ctx, spec, None).is_err());
    assert!(crate::regression::generate(&ctx, "Data08", &d.pous[0], 32).is_err());
}

#[test]
fn feedback_events_only_drive_external_inputs_after_warmup() {
    let tags = regression_tags();
    let gate = block(
        1,
        OR6,
        vec![en(), pt(1), pt(3), open(), open(), open(), open()],
        vec![out_pt(3)],
    );
    let d = doc(vec![gate], vec![], 2);
    let generated =
        crate::regression::generate(&regression_ctx(&d, &tags), "Data01", &d.pous[0], 32).unwrap();
    let pulse = generated.spec["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "rise and reset")
        .unwrap();
    assert_eq!(pulse["events"][0]["at"], "6t");
    assert!(pulse["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["set"].get("result").is_none()));
    assert_eq!(pulse["expect"][0]["equals"], 0.);
    assert_eq!(pulse["expect"][3]["equals"], 1.);
}

#[test]
fn avlmt_slew_range_status_hysteresis_and_parameter_errors() {
    let mut limiter = Avlmt::default();
    let mut step = |x, lo, hi, rate, z| limiter.step(&[1., x, lo, hi, rate, z], 0.5);
    assert_eq!(step(5., -10., 10., 4., 0.), [2., 1.]);
    assert_eq!(step(0., -10., 10., 4., 0.), [0., 0.]);
    assert_eq!(step(-20., -10., 10., 4., 0.), [-2., 3.]);
    assert_eq!(step(20., -10., 10., 4., 0.), [0., 5.]);
    assert_eq!(step(12., -10., 10., 20., 0.5), [10., 5.]);
    assert_eq!(step(9.9, -10., 10., 20., 0.5), [9.9, 4.]);
    assert_eq!(step(9., -10., 10., 20., 0.5), [9., 0.]);
    assert_eq!(step(8., 10., 1., 1., 0.), [8., 15.]);
    assert_eq!(step(8., 0., 1., 2., 0.), [8., 15.]);
    assert_eq!(step(8., 0., 10., 1., 2.), [8., 15.]);
    assert_eq!(step(5., 0., 10., 2., 0.), [7., 1.]);
    assert!(step(f64::NAN, 0., 10., 2., 0.).iter().all(|v| v.is_nan()));
}

#[test]
fn avlmt_runs_per_instance_at_the_program_period() {
    let limiter = |n, x| {
        block(
            n,
            AVLMT,
            vec![en(), cst(x), cst(-10.), cst(10.), cst(4.), cst(0.)],
            vec![out_open(), out_open()],
        )
    };
    let d = doc(vec![limiter(1, 3.), limiter(2, -3.)], vec![], 10);
    let run = simulate(&request(
        &d,
        11,
        vec![
            ("a".into(), out_watch(1, 1)),
            ("qs".into(), out_watch(1, 2)),
            ("b".into(), out_watch(2, 1)),
        ],
    ))
    .unwrap();
    assert!(run.unsupported.is_empty());
    assert_eq!(run.rows[0].values, vec![Some(2.), Some(1.), Some(-2.)]);
    assert_eq!(run.rows[9].values, run.rows[0].values);
    assert_eq!(run.rows[10].values, vec![Some(3.), Some(0.), Some(-3.)]);
}

#[test]
fn generated_limiter_sweep_keeps_bounds_distinct_and_crosses_both() {
    let mut tags = regression_tags();
    let mut result = tags[&3].clone();
    result.tag = "limited".into();
    tags.insert(4, result);
    let limit = block(
        17,
        AVLMT,
        vec![en(), pt(1), pt(2), pt(3), cst(3.), cst(0.)],
        vec![out_pt(4), out_open()],
    );
    let d = doc(vec![limit], vec![], 10);
    let g =
        crate::regression::generate(&regression_ctx(&d, &tags), "Data17", &d.pous[0], 32).unwrap();
    let case = g.spec["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "AVLMT #17 sweep")
        .unwrap();
    let q: Vec<_> = case["expect"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["point"] == "limited")
        .map(|e| e["equals"].as_f64().unwrap())
        .collect();
    assert_eq!(q, vec![0., 1.5, 3., 1.5]);
    let qs: Vec<_> = case["expect"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["point"] == "P:#17.out2")
        .map(|e| e["equals"].as_f64().unwrap())
        .collect();
    assert_eq!(qs, vec![0., 5., 5., 3.]);
    let mut changed = d.clone();
    changed.pous[0].blocks[0].inputs[4] = cst(1.);
    assert!(
        crate::spec::run_spec(&regression_ctx(&changed, &tags), &g.spec, Some("sweep"))
            .unwrap()
            .iter()
            .any(|o| !o.passed)
    );
}

#[test]
fn warn_on_static_outputs_and_invalid_function_selectors() {
    let tags = regression_tags();
    let calc = block(9, ALGFX, vec![en(), cst(0.), pt(1), pt(2)], vec![out_pt(3)]);
    let d = doc(vec![calc], vec![], 1);
    let g =
        crate::regression::generate(&regression_ctx(&d, &tags), "Data01", &d.pous[0], 32).unwrap();
    assert!(g.notes.iter().any(|s| s.contains("ALGFX constant FX")));
    assert!(g.notes.iter().any(|s| s.contains("remained constant")));
}

#[test]
fn limiter_with_internal_input_never_overwrites_feedback_in_its_sweep() {
    let mut tags = regression_tags();
    let mut result = tags[&3].clone();
    result.tag = "limited".into();
    tags.insert(4, result);
    let source = block(1, MOVE, vec![en(), cst(0.)], vec![out_pt(1)]);
    let limit = block(
        2,
        AVLMT,
        vec![en(), pt(1), pt(2), pt(3), cst(3.), cst(0.)],
        vec![out_pt(4), out_open()],
    );
    let d = doc(vec![source, limit], vec![], 10);
    let g =
        crate::regression::generate(&regression_ctx(&d, &tags), "Data17", &d.pous[0], 32).unwrap();
    let case = g.spec["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "AVLMT #2 moving limits")
        .unwrap();
    assert!(case["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["set"].get("first").is_none()));
    let q: Vec<_> = case["expect"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["point"] == "limited")
        .map(|e| e["equals"].as_f64().unwrap())
        .collect();
    assert_eq!(q, vec![0., 3., 3., -3.]);
}
