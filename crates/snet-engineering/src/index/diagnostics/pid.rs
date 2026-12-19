use super::*;

// Ratios only use instants with all necessary measurements. A gap resets
// crossing detection; changes of setpoint or mode start a new segment.
pub(super) fn metrics(g: &Samples, from: i64, n: usize) -> Value {
    let mut abs = 0.0;
    let mut square = 0.0;
    let mut pairs = 0usize;
    let mut high = 0;
    let mut low = 0;
    let mut bounded = 0;
    let mut automatic = 0;
    let mut manual = 0;
    let mut crossings = Vec::new();
    let mut last_sign = None;
    let mut changes = Vec::new();
    let mut change_count = 0;
    let mut extrema = BTreeMap::new();
    let mut segment = Vec::new();
    let mut intervals = Vec::new();
    let mut finish = |segment: &mut Vec<i64>| {
        if segment.len() >= 3 {
            intervals.append(segment);
        } else {
            segment.clear();
        }
    };
    for name in [
        "PV", "SV", "MV", "Q", "AM", "KP", "TI", "TD", "MH", "ML", "PS", "HS", "LS", "IS", "DE",
    ] {
        let Some(row) = g.get(name) else { continue };
        let mut values = row.iter().flatten().copied();
        let first = values.next();
        let last = row.iter().rev().flatten().next();
        extrema.insert(name,json!({"first_observed":first,"last_observed":last,"min":row.iter().flatten().copied().reduce(f64::min),"max":row.iter().flatten().copied().reduce(f64::max)}));
    }
    let mut last_cross = None;
    for i in 0..n {
        let now = from + i as i64;
        for pin in [
            "AM", "SV", "KP", "TI", "TD", "MH", "ML", "PS", "HS", "LS", "IS", "DE",
        ] {
            if i > 0 {
                if let (Some(a), Some(b)) = (at(g, pin, i - 1), at(g, pin, i)) {
                    if a != b {
                        change_count += 1;
                        if changes.len() < 250 {
                            changes.push(json!({"time":now,"pin":pin,"before":a,"after":b}))
                        }
                        finish(&mut segment);
                        last_sign = None;
                        last_cross = None;
                    }
                }
            }
        }
        let am = at(g, "AM", i);
        match am {
            Some(0.0) => automatic += 1,
            Some(1.0) => manual += 1,
            _ => {}
        }
        if let (Some(q), Some(mh), Some(ml)) = (at(g, "Q", i), at(g, "MH", i), at(g, "ML", i)) {
            if mh > ml {
                bounded += 1;
                let eps = (mh - ml) * 0.001;
                if q >= mh - eps {
                    high += 1
                }
                if q <= ml + eps {
                    low += 1
                }
            }
        }
        if let (Some(pv), Some(sv)) = (at(g, "PV", i), at(g, "SV", i)) {
            let error = pv - sv;
            abs += error.abs();
            square += error * error;
            pairs += 1;
            if am != Some(0.0) {
                finish(&mut segment);
                last_sign = None;
                last_cross = None;
                continue;
            }
            let dead = at(g, "DE", i).unwrap_or(0.0).abs();
            if error.abs() <= dead {
                continue;
            }
            let sign = error.is_sign_positive();
            if last_sign.is_some_and(|s| s != sign) {
                if let Some(previous) = last_cross {
                    segment.push(now - previous)
                }
                crossings.push(now);
                last_cross = Some(now);
            }
            last_sign = Some(sign);
        } else {
            finish(&mut segment);
            last_sign = None;
            last_cross = None
        }
    }
    finish(&mut segment);
    let period = if intervals.len() >= 3 {
        Some(2.0 * intervals.iter().sum::<i64>() as f64 / intervals.len() as f64)
    } else {
        None
    };
    let mut missing = Vec::new();
    if pairs == 0 {
        missing.push("No simultaneous PV and SV observations")
    }
    if bounded == 0 {
        missing.push("No comparable Q, MH and ML")
    }
    if automatic == 0 {
        missing.push("No confirmed automatic-mode interval")
    }
    json!({"pins":extrema,"paired_samples":pairs,"auto_samples":automatic,"manual_samples":manual,
        "mean_absolute_error":(pairs>0).then(||abs/pairs as f64),
        "root_mean_square_error":(pairs>0).then(||(square/pairs as f64).sqrt()),
        "saturation":{"comparable_samples":bounded,"high_samples":high,"low_samples":low,
            "fraction":(bounded>0).then(||(high+low) as f64/bounded as f64),"tolerance_fraction":0.001},
        "oscillation":{"auto_error_crossings":crossings.len(),"approx_period_seconds":period,"basis":"twice the mean interval between adjacent automatic-mode error crossings outside DE in segments with at least four crossings; not proof of a sustained oscillation"},
        "change_count":change_count,"changes":changes,"limitations":missing})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_segments_do_not_combine_into_a_period() {
        let grid = Samples::from([
            ("AM".into(), vec![Some(0.); 12]),
            ("SV".into(), vec![Some(0.); 12]),
            ("PV".into(), [Some(1.), Some(-1.), Some(1.), None].repeat(3)),
        ]);
        let report = metrics(&grid, 0, 12);
        assert_eq!(report["oscillation"]["auto_error_crossings"], 6);
        assert!(report["oscillation"]["approx_period_seconds"].is_null());
    }
    #[test]
    fn separates_output_and_manual_command_and_resets_crossings() {
        let mut g = Samples::new();
        for (pin, v) in [
            ("MH", 100.),
            ("ML", 0.),
            ("Q", 100.),
            ("MV", 50.),
            ("AM", 0.),
            ("SV", 10.),
        ] {
            g.insert(pin.into(), vec![Some(v); 8]);
        }
        g.insert(
            "PV".into(),
            vec![
                Some(11.),
                Some(9.),
                Some(11.),
                Some(9.),
                Some(11.),
                None,
                Some(9.),
                Some(10.),
            ],
        );
        g.insert(
            "KP".into(),
            vec![Some(1.); 7].into_iter().chain([Some(2.)]).collect(),
        );
        let m = metrics(&g, 100, 8);
        assert_eq!(m["oscillation"]["auto_error_crossings"], 4);
        assert_eq!(m["oscillation"]["approx_period_seconds"], 2.0);
        assert_eq!(m["paired_samples"], 7);
        assert_eq!(m["saturation"]["high_samples"], 8);
        assert_eq!(m["changes"][0]["time"], 107);
        assert!(metrics(&Samples::new(), 1, 2)["mean_absolute_error"].is_null());
    }
}
