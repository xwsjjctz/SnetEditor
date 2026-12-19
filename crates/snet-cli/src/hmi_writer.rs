//! The `/api/v2` write path: `snet_web_write::WriteService` as the HMI's [`PointWriter`].
//!
//! The service keeps its own gates (allowlist with ranges, minimum interval, audit JSONL); this
//! adapter adds two more:
//!
//! * only the configured control station (`TagId.station`) is written — the SF session targets
//!   one controller;
//! * **only float points**. The SF tag record is always sent with `flags = 0` and a float32
//!   value; that encoding is verified on site for float points only. How an int point (motor
//!   `SR1`/`SP1`, `AM` …) must be encoded (the value-type bits of `flags`) is not verified, so
//!   int points are refused with a reason instead of risking a wrong value in the controller.
//!   A refused first step stops an HMI operation before anything is sent.

use snet_hmi::core::{BoxFuture, PointWriter, TagId, WriteOutcome};
use snet_web_write::{writer::AllowedPoint, WriteService};
use std::collections::HashSet;

pub struct WriteServiceWriter {
    service: WriteService,
    station: u8,
    float_points: HashSet<u16>,
}

impl WriteServiceWriter {
    /// `float_points`: packed indices of the station's float32 points (from the point table).
    pub fn new(service: WriteService, station: u8, float_points: HashSet<u16>) -> Self {
        Self {
            service,
            station,
            float_points,
        }
    }

    fn check(&self, id: TagId) -> Result<(), String> {
        check_target(self.station, &self.float_points, id)
    }
}

/// The adapter's own gate (before the service's allowlist): right station, float point.
fn check_target(station: u8, float_points: &HashSet<u16>, id: TagId) -> Result<(), String> {
    if id.station != station {
        return Err(format!("点在站 {}，写值通道只连站 {station}", id.station));
    }
    if !float_points.contains(&id.index) {
        return Err(format!(
            "点 {} 不是浮点点：整型点的写值编码（记录 flags 的值类型位）尚未现场验证，暂不写",
            id.index
        ));
    }
    Ok(())
}

fn outcome(reply: snet_protocol::sf_write::SfReply) -> WriteOutcome {
    WriteOutcome {
        ok: reply.is_ok(),
        status: Some(reply.status),
        detail: reply.status_text().to_owned(),
    }
}

impl PointWriter for WriteServiceWriter {
    fn enabled(&self) -> bool {
        self.service.enabled()
    }

    fn write(&self, id: TagId, value: f32) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        Box::pin(async move {
            self.check(id)?;
            self.service
                .write_value(id.index, value)
                .await
                .map(outcome)
                .map_err(|error| error.to_string())
        })
    }

    fn force(
        &self,
        id: TagId,
        value: f32,
        seconds: u32,
    ) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        Box::pin(async move {
            self.check(id)?;
            self.service
                .hold(id.index, value, seconds)
                .await
                .map(outcome)
                .map_err(|error| error.to_string())
        })
    }

    fn release(&self, id: TagId) -> BoxFuture<'_, Result<WriteOutcome, String>> {
        Box::pin(async move {
            self.check(id)?;
            self.service
                .release(id.index)
                .await
                .map(|()| WriteOutcome {
                    ok: true,
                    status: None,
                    detail: "released".into(),
                })
                .map_err(|error| error.to_string())
        })
    }
}

/// `--allow-faceplates`: the float record points that faceplate operations write, with their
/// engineering range as the allowlist range. Points already in `existing` (explicit `--allow`)
/// are kept as given; points without a range are skipped (the allowlist needs one).
pub fn faceplate_allowlist(
    project: &std::path::Path,
    existing: &[AllowedPoint],
) -> anyhow::Result<Vec<AllowedPoint>> {
    use snet_apu::faceplate::enumerate;
    let catalog = snet_protocol::parse_project_directory(project, None)?;
    let report = snet_apu::inspect_project(project, &snet_apu::ApuOptions::default())?;
    let dataset = report
        .datasets
        .iter()
        .find(|d| d.directory.starts_with("Data01"))
        .or_else(|| report.datasets.first())
        .ok_or_else(|| anyhow::anyhow!("no algorithm dataset in {}", project.display()))?;
    let tags: snet_apu::analysis::TagMap = catalog
        .points
        .iter()
        .map(|point| {
            (
                u32::from(point.packed_index),
                snet_apu::analysis::TagInfo {
                    tag: point.tag.clone(),
                    comment: point.comment.clone().unwrap_or_default(),
                    engineering_low: point.engineering_low,
                    engineering_high: point.engineering_high,
                },
            )
        })
        .collect();
    let inventory = enumerate(&dataset.document, Some(&tags));
    let taken: HashSet<u16> = existing.iter().map(|point| point.index).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for target in &inventory.targets {
        for operation in &target.operations {
            for step in &operation.steps {
                let index = step.point.point;
                if taken.contains(&index) || !seen.insert(index) {
                    continue;
                }
                let Some(point) = catalog.points.iter().find(|p| p.packed_index == index) else {
                    continue;
                };
                if point.value_type != snet_protocol::ProjectValueType::Float32 {
                    continue;
                }
                let (Some(low), Some(high)) = (point.engineering_low, point.engineering_high)
                else {
                    continue;
                };
                out.push(AllowedPoint {
                    index,
                    tag: point.tag.clone(),
                    min: low.min(high),
                    max: low.max(high),
                    unit: point.unit.clone().unwrap_or_default(),
                });
            }
        }
    }
    Ok(out)
}

/// Packed indices of the float32 points of the project's station, and that station's index.
pub fn float_points(project: &std::path::Path) -> anyhow::Result<(u8, HashSet<u16>)> {
    let catalog = snet_protocol::parse_project_directory(project, None)?;
    let points = catalog
        .points
        .iter()
        .filter(|point| point.value_type == snet_protocol::ProjectValueType::Float32)
        .map(|point| point.packed_index)
        .collect();
    Ok((catalog.station, points))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_float_points_of_the_configured_station_pass_the_gate() {
        let floats: HashSet<u16> = [10, 12].into_iter().collect();
        let id = |station, index| TagId { station, index };
        assert!(check_target(0, &floats, id(0, 10)).is_ok());
        let int_point = check_target(0, &floats, id(0, 11)).unwrap_err();
        assert!(int_point.contains("不是浮点点"), "{int_point}");
        let other_station = check_target(0, &floats, id(1, 10)).unwrap_err();
        assert!(other_station.contains("只连站 0"), "{other_station}");
    }
}
