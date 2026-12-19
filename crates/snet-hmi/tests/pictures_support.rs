//! Shared helpers of the picture tests: synthetic picture text, a throw-away project folder,
//! a fake live table and a fake symbol resolver. Synthetic data only.
#![allow(dead_code)]

use chrono::Utc;
use snet_hmi::core::{LiveSource, LiveValue, SymbolResolver, TagId};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A project folder with `Data63/pic/` under the system temp dir, removed on drop.
pub struct TempProject {
    pub root: PathBuf,
}

impl Default for TempProject {
    fn default() -> Self {
        Self::new()
    }
}

impl TempProject {
    pub fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "snet-hmi-pictures-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(root.join("Data63").join("pic")).expect("create temp project");
        Self { root }
    }

    pub fn pic_dir(&self) -> PathBuf {
        self.root.join("Data63").join("pic")
    }

    pub fn write(&self, file: &str, bytes: &[u8]) {
        fs::write(self.pic_dir().join(file), bytes).expect("write project file");
    }

    /// Project text files are GBK, like the vendor's.
    pub fn write_text(&self, file: &str, text: &str) {
        let (bytes, _, _) = encoding_rs::GBK.encode(text);
        self.write(file, &bytes);
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn project_path(project: &TempProject) -> &Path {
    &project.root
}

// ---------------------------------------------------------------------------------------
// Picture text
// ---------------------------------------------------------------------------------------

/// `<P>` of a class-7 (or other class) property; `link` is a full `<L>…</L>` block.
pub fn prop(class: u32, id: u32, vtype: u32, value: &str, link: Option<&str>) -> String {
    format!(
        "<P>\n{class}\n{id}\n1\n{vtype}\n0\n30\n0\n{value}\n{}</P>\n",
        link.map(|l| format!("{l}\n")).unwrap_or_default()
    )
}

/// `<P>` of an instance extension property: `[group, type, ?, ?, "NAME", "", 0, value]`.
pub fn ext_prop(id: u32, vtype: u32, name: &str, value: &str, link: Option<&str>) -> String {
    format!(
        "<P>\n9\n{id}\n10\n{vtype}\n4\n6\n\"{name}\"\n\"\"\n0\n{value}\n{}</P>\n",
        link.map(|l| format!("{l}\n")).unwrap_or_default()
    )
}

pub fn num_prop(id: u32, value: &str) -> String {
    prop(7, id, 0, value, None)
}

/// `<L>` block: expression, rule, source type, script type, optional rule block.
pub fn link(expression: &str, rule: u32, script_type: u32, block: &str) -> String {
    format!("<L>\n5\n\"{expression}\"\n{rule}\n0\n\"\"\n{script_type}\n{block}</L>")
}

pub fn object(kind: u32, props: &[String], events: &str, children: &[String]) -> String {
    format!(
        "<O>\n{kind}\n<Ps>\n{}</Ps>\n<Es>\n{events}</Es>\n{}</O>\n",
        props.concat(),
        children.concat()
    )
}

/// `<A>`: `(type, value)` parameter pairs are given as ready-made token text.
pub fn action(
    code: u32,
    category: u32,
    target: &str,
    params: &[&str],
    condition: &str,
    delay: u32,
) -> String {
    let n = 10 + 2 * params.len();
    let params: String = params.iter().map(|p| format!("{p}\n")).collect();
    format!(
        "<A>\n{n}\n{category}\n{code}\n\"赋值\"\n\"\"\n\"\"\n\"{condition}\"\n\"{target}\"\n{}\n{params}{delay}\n2\n</A>\n",
        params_len(&params)
    )
}

fn params_len(params: &str) -> usize {
    // Every parameter is two tokens (type, value) on separate lines.
    params.lines().count() / 2
}

pub fn event(id: u32, actions: &[String]) -> String {
    format!(
        "<E>\n3\n{id}\n0\n0\n<As>\n{}</As>\n</E>\n",
        actions.concat()
    )
}

pub fn picture_text(canvas: &[String]) -> String {
    let canvas = object(
        101,
        &[num_prop(3, "800"), num_prop(4, "600"), num_prop(28, "0")],
        "",
        canvas,
    );
    format!(
        "<sfz>\n0\n</sfz>\n{}",
        object(
            1001,
            &[num_prop(3, "800"), num_prop(4, "600"), num_prop(192, "1")],
            "",
            &[canvas]
        )
    )
}

/// `.dtx` records back to back: `[id u32][len u32][bytes]`.
pub fn dtx(records: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, body) in records {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
    }
    out
}

pub fn button_record(caption: &str) -> Vec<u8> {
    let mut record = vec![0u8; 132];
    record[12..16].copy_from_slice(&0x00FF_FFFFu32.to_le_bytes());
    record[16..20].copy_from_slice(&0x00D2_7619u32.to_le_bytes());
    record[32..36].copy_from_slice(&160u32.to_le_bytes());
    record[36..36 + caption.len()].copy_from_slice(caption.as_bytes());
    record
}

pub fn value_box_record(packed_index: u32, tag: &str, unit: &str, decimals: u32) -> Vec<u8> {
    let mut record = vec![0u8; 208];
    record[0..4].copy_from_slice(&packed_index.to_le_bytes());
    record[4..8].copy_from_slice(&decimals.to_le_bytes());
    record[8..8 + unit.len()].copy_from_slice(unit.as_bytes());
    record[48..52].copy_from_slice(&12u32.to_le_bytes());
    record[92..96].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    record[112..112 + tag.len()].copy_from_slice(tag.as_bytes());
    record
}

/// A `PicGroup.cfg` with the given `(name, kind, width, height, id)` pictures.
pub fn group_cfg(pictures: &[(&str, u32, u32, u32, u32)]) -> String {
    let mut text = String::from("[Root*0]\n");
    for (name, kind, width, height, id) in pictures {
        text.push_str(&format!(
            "{name}={id}\u{1}{kind}\u{1}\u{1}0\u{1}0\u{1}{width}\u{1}{height}\u{1}0\u{1}7\u{1}0\u{1}0\n"
        ));
    }
    text
}

pub fn project_cfg(startup: &str, order: &[&str]) -> String {
    let mut general = vec!["52".to_owned(), "1".into(), "\"d\"".into(), "\"OS\"".into()];
    general.push("\"\"".into());
    general.push("\"\"".into());
    general.push(format!("\"{startup}\""));
    format!(
        "<prj>\n<prj_general>\n{}\n</prj_general>\n<prj_pic_order>\n{}\n{}\n</prj_pic_order>\n<prj_pic_user>\n0\n</prj_pic_user>\n</prj>\n",
        general.join("\n"),
        order.len(),
        order.join("\n")
    )
}

// ---------------------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------------------

#[derive(Default)]
pub struct FakeLive(pub HashMap<TagId, LiveValue>);

impl FakeLive {
    pub fn with(values: &[(u16, f64)]) -> Self {
        Self(
            values
                .iter()
                .map(|(index, value)| {
                    (
                        TagId {
                            station: 0,
                            index: *index,
                        },
                        LiveValue {
                            value: *value,
                            quality: Some(0x44),
                            alarm_word: Some(0),
                            updated_at: Utc::now(),
                            stale: false,
                            source: "test".into(),
                        },
                    )
                })
                .collect(),
        )
    }

    pub fn mark_stale(mut self, index: u16) -> Self {
        if let Some(value) = self.0.get_mut(&TagId { station: 0, index }) {
            value.stale = true;
        }
        self
    }
}

impl LiveSource for FakeLive {
    fn get(&self, id: TagId) -> Option<LiveValue> {
        self.0.get(&id).cloned()
    }
}

/// `S0_B_2.SP1` → the point with packed index 10 (FV1001 of the synthetic registry).
pub struct FakeSymbols;

impl SymbolResolver for FakeSymbols {
    fn resolve_pin(&self, symbol: &str) -> Option<TagId> {
        (symbol == "S0_B_2.SP1").then_some(TagId {
            station: 0,
            index: 10,
        })
    }
}

// ---------------------------------------------------------------------------------------
// The synthetic project used by the service and HTTP tests
// ---------------------------------------------------------------------------------------

/// Event 1 (press): pulse on P1001_Y; event 2 (click): analog dialog + open picture.
pub fn button_events() -> String {
    let press = event(
        1,
        &[
            action(18, 1, "P1001_Y.AV", &["3\n0", "3\n1"], "", 0),
            action(18, 1, "P1001_Y.AV", &["3\n0", "3\n0"], "", 40),
        ],
    );
    let click = event(
        2,
        &[
            action(
                10,
                1,
                "FV1001.AV",
                &["3\n1", "4\n\"设定值\"", "3\n1", "0\n0", "0\n50"],
                "",
                0,
            ),
            action(1, 2, "", &["4\n\"Pop1\""], "", 0),
        ],
    );
    format!("{press}{click}")
}

pub fn main_picture() -> String {
    let rect = object(
        11,
        &[
            num_prop(1, "10"),
            num_prop(2, "20"),
            num_prop(3, "30"),
            num_prop(4, "40"),
            num_prop(192, "10"),
            prop(
                7,
                24,
                0,
                "0",
                Some(&link(
                    "FV1001.AV",
                    1,
                    0,
                    "<r_l>\n4\n0\n100\n0\n100\n</r_l>\n",
                )),
            ),
        ],
        "",
        &[],
    );
    let label = object(
        31,
        &[
            num_prop(3, "50"),
            num_prop(4, "16"),
            num_prop(192, "11"),
            prop(
                7,
                100,
                4,
                "\"液位\"",
                Some(&link(
                    "CN_En.AV",
                    2,
                    0,
                    "<r_st>\n9\n1\n4\n2\n0\n10\n\"液位\"\n1\n20\n\"Level\"\n</r_st>\n",
                )),
            ),
        ],
        "",
        &[],
    );
    let gallery = object(
        103,
        &[
            num_prop(1, "100"),
            num_prop(2, "100"),
            num_prop(3, "60"),
            num_prop(4, "60"),
            num_prop(192, "20"),
            prop(9, 9999, 3, "10", Some(&link("FV1001", 0, 0, ""))),
            ext_prop(10256, 4, "NAME", "\"Pump\"", None),
            ext_prop(10257, 3, "运行颜色", "65280", None),
            ext_prop(
                10258,
                4,
                "LABEL",
                "\"泵\"",
                Some(&link(
                    "CN_En.AV",
                    2,
                    0,
                    "<r_st>\n9\n1\n4\n2\n0\n10\n\"泵\"\n1\n20\n\"Pump\"\n</r_st>\n",
                )),
            ),
        ],
        "",
        &[
            object(
                11,
                &[
                    num_prop(192, "21"),
                    prop(7, 120, 3, "1", Some(&link(".QS", 0, 1, ""))),
                ],
                "",
                &[],
            ),
            object(
                11,
                &[
                    num_prop(192, "22"),
                    prop(7, 28, 3, "255", Some(&link(".AM", 0, 1, ""))),
                ],
                "",
                &[],
            ),
            object(
                31,
                &[
                    num_prop(192, "23"),
                    prop(
                        7,
                        100,
                        4,
                        "\"0\"",
                        Some(&link(
                            ".AV",
                            3,
                            2,
                            "<r_f>\n5\n0\n0\n2\n0\n\"%.1f\"\n</r_f>\n",
                        )),
                    ),
                ],
                "",
                &[],
            ),
            object(
                31,
                &[
                    num_prop(192, "24"),
                    prop(7, 100, 4, "\"x\"", Some(&link(".NAME", 0, 1, ""))),
                ],
                "",
                &[],
            ),
            object(
                11,
                &[
                    num_prop(192, "25"),
                    prop(7, 28, 3, "0", Some(&link(".运行颜色 + 1", 0, 1, ""))),
                ],
                "",
                &[],
            ),
            object(
                31,
                &[
                    num_prop(192, "26"),
                    prop(7, 100, 4, "\"x\"", Some(&link(".LABEL", 0, 1, ""))),
                ],
                "",
                &[],
            ),
        ],
    );
    let line = object(
        1,
        &[
            num_prop(3, "0"),
            num_prop(4, "100"),
            num_prop(16, "90"),
            num_prop(192, "30"),
            num_prop(1000, "50"),
            num_prop(1002, "50"),
            num_prop(1003, "300"),
        ],
        "",
        &[],
    );
    let button = object(
        104,
        &[
            num_prop(1, "300"),
            num_prop(2, "300"),
            num_prop(3, "60"),
            num_prop(4, "24"),
            num_prop(192, "40"),
            num_prop(310, "11201"),
        ],
        &button_events(),
        &[],
    );
    let value_box = object(
        104,
        &[
            num_prop(1, "400"),
            num_prop(2, "300"),
            num_prop(3, "80"),
            num_prop(4, "24"),
            num_prop(192, "41"),
            num_prop(310, "30000"),
        ],
        "",
        &[],
    );
    let adder = object(
        11,
        &[num_prop(192, "50")],
        &event(
            2,
            &[
                action(19, 1, "FV1001.AV", &["3\n0", "0\n5"], "", 0),
                action(18, 1, "S0_B_2.SP1", &["3\n0", "0\n3"], "", 0),
                action(18, 1, "NOPE.AV", &["3\n0", "0\n3"], "", 0),
                action(18, 1, ".SP", &["3\n0", "0\n3"], "", 0),
            ],
        ),
        &[],
    );
    let conditional = object(
        11,
        &[num_prop(192, "51")],
        &event(
            2,
            &[action(
                18,
                1,
                "P1001_Y.AV",
                &["3\n1", "3\n1"],
                "FV1001.AV > 10",
                0,
            )],
        ),
        &[],
    );
    let scripted = object(
        31,
        &[
            num_prop(192, "52"),
            prop(
                7,
                100,
                4,
                "\"x\"",
                Some(&link(
                    "IF FV1001.AV > 10 THEN 1 ELSE 0 END IF",
                    2,
                    1,
                    "<r_st>\n9\n1\n4\n2\n0\n0\n\"low\"\n1\n1\n\"high\"\n</r_st>\n",
                )),
            ),
            prop(7, 28, 3, "0", Some(&link("not P1001_Y", 0, 2, ""))),
            prop(7, 131, 3, "0", Some(&link("mystery(FV1001.AV)", 0, 1, ""))),
            prop(7, 120, 3, "1", Some(&link("FV1001.QS", 0, 0, ""))),
        ],
        "",
        &[],
    );
    let session = object(
        11,
        &[num_prop(192, "60")],
        &event(
            1,
            &[
                action(40, 9, "", &["3\n1"], "", 0),
                action(70, 4, "", &["4\n\"x=1\""], "", 0),
                action(27, 1, "P1001_Y.AV", &["3\n0"], "", 0),
                action(28, 1, "TI1001.AV", &["3\n0", "3\n3"], "", 0),
            ],
        ),
        &[],
    );
    picture_text(&[
        rect,
        label,
        gallery,
        line,
        button,
        value_box,
        adder,
        conditional,
        scripted,
        session,
    ])
}

pub fn popup_picture() -> String {
    picture_text(&[object(
        11,
        &[
            num_prop(192, "70"),
            prop(7, 120, 3, "1", Some(&link(".AM==1", 0, 2, ""))),
        ],
        "",
        &[],
    )])
}

pub fn build_project() -> TempProject {
    let project = TempProject::new();
    project.write(
        "PicGroup.cfg",
        group_cfg(&[
            ("Main", 0, 800, 600, 1),
            ("Pop1", 1, 180, 380, 2),
            ("Ghost", 1, 100, 100, 3),
        ])
        .as_bytes(),
    );
    project.write_text("PicProject.cfg", &project_cfg("Main", &["Main"]));
    project.write_text("Main.pic", &main_picture());
    project.write(
        "Main.dtx",
        &dtx(&[
            (40, button_record("Run")),
            (41, value_box_record(12, "TI1001", "C", 1)),
        ]),
    );
    project.write_text("Pop1.pic", &popup_picture());
    project
}

/// A resolver that knows no pins.
pub struct NoSymbols;

impl SymbolResolver for NoSymbols {
    fn resolve_pin(&self, _symbol: &str) -> Option<TagId> {
        None
    }
}
