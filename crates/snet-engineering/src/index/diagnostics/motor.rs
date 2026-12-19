use super::*;

const START: &[&str] = &["SR1", "SR2", "SR3", "OP1", "OP2", "OP3"];
const STOP: &[&str] = &["SP1", "SP2", "SP3", "CL1", "CL2", "CL3", "STP"];
const RUN: &[&str] = &["RF", "OPF"];
const OUTPUT: &[&str] = &["DVDO", "SRDO", "QOC", "QOP"];

fn any_on(g: &Samples, names: &[&str], i: usize) -> bool {
    names.iter().any(|p| at(g, p, i) == Some(1.0))
}
fn edge(g: &Samples, names: &[&str], i: usize) -> bool {
    i > 0
        && names
            .iter()
            .any(|p| at(g, p, i - 1) == Some(0.) && at(g, p, i) == Some(1.))
}

fn timeout(g: &Samples, i: usize) -> Num {
    at(g, "DOT", i).filter(|v| *v > 0.0 && *v <= 86400.)
}

pub(super) fn metrics(g: &Samples, from: i64, n: usize) -> Value {
    let mut timeline = Vec::new();
    let mut transitions = 0;
    let mut starts = Vec::new();
    let mut faults = Vec::new();
    let mut pending_output = None;
    for i in 0..n {
        let time = from + i as i64;
        // Use observed edges only. A high value at the start of a window or
        // after a gap cannot establish when the command was issued.
        if edge(g, STOP, i) {
            pending_output = None;
        }
        if edge(g, START, i) {
            starts.push((i, "command"));
            let window = timeout(g, i).map_or(60, |v| v.ceil() as usize);
            pending_output = Some(i + window);
        }
        if edge(g, OUTPUT, i) && !any_on(g, OUTPUT, i - 1) {
            if !pending_output.take().is_some_and(|deadline| i <= deadline)
                && !any_on(g, START, i)
                && !any_on(g, START, i - 1)
            {
                starts.push((i, "output"));
            }
        }
        for (pin, row) in g {
            let value = row[i];
            if i > 0 && value == row[i - 1] || i == 0 && value.is_none() {
                continue;
            }
            if pin == "DS" && value == Some(9.0) {
                faults.push(time)
            }
            if transitions < 500 {
                timeline.push(json!({"time":time,"pin":pin,"value":value,"edge_observed":i>0&&row[i-1].is_some()&&value.is_some()}));
            }
            transitions += 1;
        }
    }
    let mut attempts = Vec::new();
    for (pos, &(start, basis)) in starts.iter().enumerate().take(200) {
        let timeout = timeout(g, start);
        let max_window = timeout.map_or(60, |v| v.ceil() as usize);
        let deadline = start + max_window;
        let mut end = deadline.min(n - 1);
        if let Some((next, _)) = starts.get(pos + 1) {
            end = end.min(next - 1)
        }
        let stop = (start..=end).find(|i| edge(g, STOP, *i));
        if let Some(t) = stop {
            end = t
        }
        let run = (start..=end).find(|i| any_on(g, RUN, *i));
        let fault = (start..=end).find(|i| any_on(g, &["DF"], *i));
        let ds = (start..=end).find(|i| at(g, "DS", *i) == Some(9.));
        let known = |i| RUN.iter().any(|p| matches!(at(g, p, i), Some(0.0 | 1.0)));
        let continuous = (start..=end).all(known);
        let delay = run
            .filter(|&r| !any_on(g, RUN, start - 1) && (start - 1..=r).all(known))
            .map(|r| r - start);
        let output = (start..=end).find(|i| any_on(g, OUTPUT, *i));
        let observation = if any_on(g, RUN, start - 1) {
            "feedback_already_active"
        } else if run.is_some() {
            "feedback_observed"
        } else if stop.is_some() {
            "stop_observed"
        } else if !continuous || end < deadline || timeout.is_none() {
            "incomplete"
        } else {
            "no_feedback_in_sampled_window"
        };
        let timestamp = |i: usize| from + i as i64;
        attempts.push(json!({"start":timestamp(start),"basis":basis,"through":timestamp(end),
            "timeout_seconds":timeout,"feedback_first":run.map(timestamp),
            "feedback_delay_seconds":delay,"output_first":output.map(timestamp),
            "stop":stop.map(timestamp),"electrical_fault":fault.map(timestamp),"ds9":ds.map(timestamp),
            "feedback_contiguous":continuous,"observation":observation}));
    }
    json!({"attempts":attempts,"attempt_count":starts.len(),"transitions":timeline,"transition_count":transitions,
        "ds9_observed":faults.into_iter().take(200).collect::<Vec<_>>(),
        "basis":"One-second historical samples. DS=9 denotes opening/start failure; no electrical cause inferred. Brief pulses may be absent."})
}

// Bracketing observations are not proof of uninterrupted coverage.
pub(super) fn annotate(analysis: &mut Value, physical: &Value) {
    if let Some(attempts) = analysis["attempts"].as_array_mut() {
        for attempt in attempts {
            let start = attempt["start"].as_i64().unwrap() * 1000;
            let end = attempt["through"].as_i64().unwrap() * 1000;
            let coverage:Vec<_>=physical["channels"].as_array().into_iter().flatten().map(|row|{
                let first=row["first_observation"]["observed_ms"].as_i64();
                let last=row["last_observation"]["observed_ms"].as_i64();
                let span=match (first,last){
                    (Some(a),Some(b)) if a<=start&&b>=end=>"bracketed",
                    (Some(a),Some(b)) if b>=start&&a<=end=>"partial",
                    _=>"outside"
                };
                json!({"pins":row["candidate_pins"],"sender":row["sender"],"project_match":row["project_match"],"time_coverage":span})
            }).collect();
            attempt["capture_coverage"] = json!(coverage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_and_delayed_output_are_one_attempt() {
        let grid = Samples::from([
            ("SR1".into(), vec![Some(0.), Some(1.), Some(0.), Some(0.)]),
            ("DVDO".into(), vec![Some(0.), Some(0.), Some(1.), Some(1.)]),
            ("RF".into(), vec![Some(0.); 4]),
            ("DOT".into(), vec![Some(2.); 4]),
        ]);
        let report = metrics(&grid, 10, 4);
        assert_eq!(report["attempt_count"], 1);
        assert_eq!(report["attempts"][0]["output_first"], 12);
        assert_eq!(
            report["attempts"][0]["observation"],
            "no_feedback_in_sampled_window"
        );
    }
    #[test]
    fn delayed_output_after_a_short_command_does_not_restart_the_timer() {
        let grid = Samples::from([
            (
                "SR1".into(),
                vec![Some(0.), Some(1.), Some(0.), Some(0.), Some(0.)],
            ),
            (
                "DVDO".into(),
                vec![Some(0.), Some(0.), Some(0.), Some(1.), Some(1.)],
            ),
            ("DOT".into(), vec![Some(3.); 5]),
        ]);
        let report = metrics(&grid, 10, 5);
        assert_eq!(report["attempt_count"], 1);
        assert_eq!(report["attempts"][0]["output_first"], 13);
        assert_eq!(report["attempts"][0]["through"], 14);
    }
    #[test]
    fn late_capture_and_gap_never_imply_a_missing_feedback_wire() {
        let g = Samples::from([
            (
                "SR1".into(),
                vec![
                    Some(0.),
                    Some(1.),
                    Some(0.),
                    Some(0.),
                    Some(1.),
                    Some(0.),
                    Some(0.),
                ],
            ),
            (
                "RF".into(),
                vec![
                    Some(0.),
                    Some(0.),
                    Some(1.),
                    Some(0.),
                    Some(0.),
                    None,
                    Some(0.),
                ],
            ),
            ("DOT".into(), vec![Some(2.); 7]),
        ]);
        let mut report = metrics(&g, 10, 7);
        assert_eq!(report["attempts"][0]["feedback_delay_seconds"], 1);
        assert_eq!(report["attempts"][1]["observation"], "incomplete");
        annotate(
            &mut report,
            &json!({"channels":[{"first_observation":{"observed_ms":15000},"last_observation":{"observed_ms":17000}}]}),
        );
        assert_eq!(
            report["attempts"][0]["capture_coverage"][0]["time_coverage"],
            "outside"
        );
    }
}
