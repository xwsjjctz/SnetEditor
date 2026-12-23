//! Command-line surface for the offline SNet tools.
//!
//! Split from the handlers so the parsing contract can be tested without any
//! socket, database or filesystem access.

use clap::{Args as ClapArgs, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

pub mod picture_analysis;
pub mod picture_scene;
pub mod process;

#[derive(Parser)]
#[command(
    name = "snet",
    version,
    propagate_version = true,
    about = "UWin SNet toolkit: decode captures, inspect engineering projects, replay traffic, read-only console",
    long_about = "UWin SNet toolkit.\n\
        \nThe default path is read-only: every command works on bytes that were already \
         received — captured datagrams, encrypted UWin project directories, or a replay of \
         a `.snetcap` file — or only listens to the SNet multicast groups.\n\
        \nWrite paths exist and are opt-in: `snet web --enable-write` (plus the separate \
         `snet-write` service) writes point values over the SF session (UDP 46601) and \
         needs an explicit controller, project ID and `SNET_WRITE_TOKEN`; `snet project \
         import/remap/set-project-id/set-snet-address` rewrite engineering files and \
         recompute their CRCs. Nothing is written without asking for it.\n\
        \nTypical flow:\n  \
         snet project inspect C:\\DCS\\CS01\n  \
         snet project import C:\\DCS\\CS01\n  \
         snet web --project C:\\DCS\\CS01 --interface-address 192.0.2.239\n  \
         snet doctor --interface-address 192.0.2.239\n  \
         snet check --interface-address 192.0.2.50 --project C:\\DCS\\CS01\n  \
         snet scan --interface 192.0.2.50\n  \
         snet simulate --to ab.snetcap --station 2 --packed-index 0x0007 --value 42.5\n  \
         snet replay ab.snetcap --persist\n\
        \nDatabase-backed commands use $SNET_DATABASE_PATH or ~/.snet/inspector.db."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: SnetCommand,
    /// Output format for structured commands.
    #[arg(long, value_enum, default_value_t = OutputFormat::Text, global = true)]
    pub output: OutputFormat,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum OutputFormat {
    Text,
    Json,
}

#[derive(ClapArgs)]
pub struct SnetArgs {
    #[command(subcommand)]
    pub command: SnetCommand,
}

#[derive(Subcommand)]
pub enum SnetCommand {
    /// Offline process evidence and user-confirmed knowledge.
    #[command(subcommand)]
    Process(process::ProcessCommand),
    /// Offline PID loop diagnostics.
    #[command(subcommand)]
    Pid(PidCommand),
    /// Offline motor diagnostics.
    #[command(subcommand)]
    Motor(MotorCommand),
    /// Inspect an existing .snetcap file.
    #[command(subcommand)]
    Capture(CaptureCommand),
    /// Build identity and supported command paths (dot-separated, without aliases).
    Version {
        #[arg(long)]
        json: bool,
    },
    /// Trace one exact tag and its _suffix auxiliaries across every station.
    Trace {
        #[command(flatten)]
        source: IndexSource,
        #[arg(long)]
        tag: String,
    },
    /// Serve the SNet HTTP API and WebSocket stream.
    Web(SnetWebArgs),
    /// Run a read-only DCS power-on communication and engineering-point coverage check.
    ///
    /// `power-on-check` is kept as an alias so existing scripts keep working.
    #[command(alias = "power-on-check")]
    Check {
        #[command(flatten)]
        check: snet_commissioning::SnetPowerOnCheckArgs,
        /// Print the complete report as JSON instead of the concise text view.
        #[arg(long)]
        json: bool,
    },
    /// 通道→点→画面 三层一致性核对（只读）
    CheckChannel(CheckChannelArgs),
    /// Validate and describe a complete captured UDP datagram.
    Inspect { file: PathBuf },
    /// Join the SNet multicast groups and print live per-sender/type counters.
    ///
    /// Receive-only: binds the multicast port, joins the groups and never sends
    /// anything. Use it to check whether a cabinet is broadcasting and which
    /// addresses/types are arriving, without a config file.
    Scan {
        /// Local IPv4 address of the interface used to join; repeatable.
        #[arg(long = "interface", value_name = "IP")]
        interfaces: Vec<std::net::Ipv4Addr>,
        /// Multicast group to join; repeatable (default: the four SNet groups).
        #[arg(long = "group", value_name = "IP")]
        groups: Vec<std::net::Ipv4Addr>,
        #[arg(long, default_value = "0.0.0.0:46286")]
        bind: String,
        /// Stop after N seconds; 0 keeps running until interrupted.
        #[arg(long, default_value_t = 0)]
        duration_seconds: u64,
        /// Refresh interval for the live table.
        #[arg(long, default_value_t = 1000)]
        interval_millis: u64,
    },
    /// Diagnose why the API returns no data: address, port, joins, live frames.
    ///
    /// Receive-only. Prints one line per check plus a verdict — 地址无效 /
    /// 端口被占用 / 组播加入失败 / 链路无流量 / 报文被过滤 / 报文无法解析 /
    /// 正常 — and the next physical checks worth doing. Exits non-zero when the
    /// receive path is broken, so it can gate a start-up script.
    Doctor(DoctorArgs),
    /// Decode a complete captured RDB UDP datagram.
    Rdb { file: PathBuf },
    /// Decode a physical I/O scan datagram without an engineering project.
    Io { file: PathBuf },
    /// Query physical I/O snapshots (electrical values, independent of RDB tags).
    IoSnapshot {
        #[arg(long)]
        connector_id: Option<String>,
        #[arg(long)]
        station: Option<u8>,
        #[arg(long)]
        module_index: Option<u8>,
        #[arg(long)]
        channel: Option<u8>,
        #[arg(long)]
        fresh_only: bool,
        /// Include full modules, including raw bytes of unknown boards.
        #[arg(long)]
        modules: bool,
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// Export the query result as JSON.
        #[arg(long)]
        export: Option<PathBuf>,
    },
    /// Decode an already unwrapped 1024-byte RDB payload.
    RdbPayload {
        station: String,
        subtype1: String,
        subtype2: String,
        file: PathBuf,
    },
    /// Decode a captured large BlackBox payload to a file.
    BlackboxDecode {
        input: PathBuf,
        destination: PathBuf,
    },
    /// Describe the recovered metadata of a large BlackBox payload.
    BlackboxInfo { file: PathBuf },
    /// Re-encode plaintext using metadata recovered from a vendor payload.
    BlackboxReencode {
        plaintext: PathBuf,
        vendor_wrapped: PathBuf,
        destination: PathBuf,
    },
    /// Decode a complete encrypted UWin project file without loading vendor DLLs.
    ProjectFileDecode {
        input: PathBuf,
        destination: PathBuf,
    },
    /// Re-encode edited plaintext back into a UWin project file, using the original as template.
    ///
    /// `TEMPLATE` supplies the vendor header and per-block algorithm keys; `PLAINTEXT` is the
    /// decoded file to wrap. The output is written to `DESTINATION` and can be verified by
    /// decoding it again. Use it on copies: the vendor `.hash` sidecar must be recomputed too.
    ProjectFileEncode {
        template: PathBuf,
        plaintext: PathBuf,
        destination: PathBuf,
        /// Accept a plaintext whose length differs from the template (text containers such as
        /// `.pic` / `.iec`): blocks are re-chunked and the header block counters rewritten.
        /// Leave it off for fixed-record files (`rdb/*.db`).
        #[arg(long)]
        allow_resize: bool,
    },
    /// Validate and describe an encrypted UWin project file.
    ProjectFileInfo { file: PathBuf },
    /// Inspect, import, and query UWin engineering project point catalogues.
    Project(SnetProjectArgs),
    /// Inspect and edit the control-algorithm (APU) artifacts of a UWin project (edits need `--to`).
    Apu(SnetApuArgs),
    /// Inspect UWin runtime pictures offline; pic edit previews or writes a separate copy.
    Pic(SnetPicArgs),
    /// Read the operator-station history database (`DataNN/hdata/*.hdb`) offline (read-only).
    History(SnetHistoryArgs),
    /// Read the operator-station event logs (`Event/*/OP_*.dat`, `SY_*.dat`) offline (read-only).
    Events(SnetEventsArgs),
    /// Query the latest received point values and AS/QS states.
    Snapshot {
        #[arg(long)]
        connector_id: Option<String>,
        #[arg(long)]
        station: Option<String>,
        #[arg(long)]
        packed_index: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        fresh_only: bool,
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// Export all returned rows to .csv or .json, inferred from the extension.
        #[arg(long, value_name = "PATH")]
        export: Option<PathBuf>,
    },
    /// Generate an offline capture with valid current/AS/QS RDB datagrams.
    Simulate {
        #[arg(long = "to", value_name = "PATH")]
        destination: PathBuf,
        #[arg(long)]
        station: String,
        #[arg(long)]
        packed_index: String,
        #[arg(
            long,
            conflicts_with = "raw_value",
            required_unless_present = "raw_value"
        )]
        value: Option<f32>,
        #[arg(long, conflicts_with = "value", required_unless_present = "value")]
        raw_value: Option<String>,
        #[arg(long, default_value = "0")]
        alarm: String,
        #[arg(long, default_value = "0")]
        quality: String,
        /// Include identical copies from two peers to exercise A/B deduplication.
        #[arg(long)]
        duplicate_ab: bool,
    },
    /// Validate or explicitly persist an offline .snetcap capture.
    Replay {
        input: PathBuf,
        #[arg(long, default_value = "snet-replay")]
        connector_id: String,
        /// Persist decoded blocks; omitted means validation-only dry run.
        #[arg(long)]
        persist: bool,
        #[arg(long, default_value_t = 250)]
        ab_dedup_window_milliseconds: u64,
        #[arg(long, default_value_t = 15)]
        stale_after_seconds: u32,
        #[arg(long, default_value_t = 60)]
        history_interval_seconds: u32,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum LintLevel {
    /// Show everything.
    Info,
    /// Only likely defects.
    Warn,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum SimOrder {
    /// Run units of ArithID.def (the editor's execution order).
    Unit,
    /// Block numbers.
    Index,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum SimDelay {
    /// DELAY Q1 = the input of the current execution (help page table; verified against the vendor simulation).
    Current,
    /// DELAY Q1 = the input of the previous execution (block library text; ruled out, comparison only).
    Previous,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum SimFbOrder {
    /// The order the blocks are saved in the function block definition (verified against the vendor simulation).
    File,
    /// The order of the function block's first expansion list in ArithID.def (ruled out; comparison only).
    List,
    /// Block numbers (no evidence for it; comparison only).
    Number,
    /// Ascending run unit (ruled out; comparison only).
    UnitAsc,
    /// Descending run unit (ruled out; comparison only).
    UnitDesc,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum SimDot {
    /// DVDRV's DOT counts executions of the block (ruled out by the vendor simulation; comparison only).
    Cycles,
    /// DVDRV's DOT is in seconds (verified against the vendor simulation).
    Seconds,
}

#[derive(ClapArgs)]
pub struct SnetApuArgs {
    #[command(subcommand)]
    pub command: SnetApuCommand,
}

#[derive(Subcommand)]
pub enum SnetApuCommand {
    /// Parse CtrlPrjSrc.iec, ArithID.def and the compiled heads; verify the APU hashes.
    Inspect {
        /// UWin engineering-project root (the directory holding Data01/ and Cfg/).
        directory: PathBuf,
        /// UWin `System` directory with Dodef_*.sfb and `FBDPlat_<n>.cnf`, used to name block types.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// Include every algorithm block and pin in the text report.
        #[arg(long)]
        blocks: bool,
        /// Only print blocks of POUs whose name contains this text (case-insensitive).
        #[arg(long, value_name = "NAME")]
        pou: Option<String>,
    },
    /// Preview adding FBD blocks/links/labels to a PROGRAM (CtrlPrjSrc.iec + ArithID.def); --to writes a copy.
    ///
    /// The UTF-8 JSON spec has the following shape: `{"pou": "...", "blocks": [{"id", "type", "x", "y",
    /// "inputs": {"2": 2.6 | "@TAG" | {"from": "id", "out": 1} | {"block": 12, "out": 1}}, "outputs": {"1": "@TAG"}}],
    /// "labels": [{"x", "y", "text"}]}`.
    /// Pins are 1-based as `apu inspect` prints them (input 1 is EN). New blocks are cloned
    /// from an existing block of the same type; run units come from the project's ArithID.def.
    /// Open the copy in the UWin algorithm editor and compile before any download.
    AddBlocks {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Explicit station directory holding apu/ and rdb/, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Block spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// UWin `System` directory with Dodef_0.sfb (block type names); needed to add blocks.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview editing what is already in a PROGRAM: pin values, wiring, deleting blocks; --to writes a copy.
    ///
    /// **Edit a copy, never the original**: without `--to` this only previews; with `--to` it writes a new
    /// directory outside the source. The spec is UTF-8 JSON {"pou": "...", "ops": [...]}; operations run in
    /// order and later ones see earlier ones. Blocks are `#N` as `apu inspect` prints them, pins are 1-based
    /// (input 1 is EN). Operations:
    /// {"op":"set_input","block":1,"pin":2,"value": 2.6 | "@TAG" | null} (null clears; a wired pin is unlinked),
    /// {"op":"set_negate","block":1,"pin":4,"negate":true[,"output":true]},
    /// {"op":"set_output","block":1,"pin":1,"value": "@TAG" | null},
    /// {"op":"link","from":{"block":1,"out":1},"to":{"block":2,"pin":3}},
    /// {"op":"unlink","to":{"block":2,"pin":3}} or {"op":"unlink","from":{"block":1,"out":1}},
    /// {"op":"delete_block","block":1}, {"op":"move_block","block":1,"x":400,"y":200} (wires attached are redrawn), {"op":"move_label","label":8800,"x":20,"y":15}, {"op":"delete_label","label":8801}.
    /// New blocks are `apu add-blocks`; chain the two through an intermediate copy (edit first, so an
    /// output can be unbound before a new block takes it over). Deleting a block is the inverse of adding
    /// one but is not byte-verified against the vendor editor: open the copy in the editor and compile.
    Edit {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Explicit station directory holding apu/ and rdb/, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Edit spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Preview structure edits of the algorithm source (delete / rename / move programs, delete
    /// groups or subprograms); --to writes a copy. NOT verified against a vendor editor save.
    ///
    /// The spec is UTF-8 JSON {"ops": [...]}: {"op":"delete_program","name":"P"},
    /// `{"op":"delete_group","name":"G"[,"subprogram":true][,"delete_members":true]}`,
    /// {"op":"rename_pou","from":"A","to":"B"}, {"op":"move_program","name":"P"} plus exactly one
    /// of "to_index" (0-based), "before", "after", and {"op":"delete_subprogram","name":"S"} (a
    /// subprogram with instances is refused). `--data-directory DataNN` edits a station's
    /// `apu/`, `--library` the subprogram library `Cfg/apu`. Compile the copy in the vendor
    /// editor (structctl.db and eng0000*.prj are regenerated there).
    Structure {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Station directory holding apu/, e.g. Data01.
        #[arg(long, conflicts_with = "library", required_unless_present = "library")]
        data_directory: Option<String>,
        /// Edit the subprogram library (`Cfg/apu`) instead of a station.
        #[arg(long)]
        library: bool,
        /// Structure spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },

    /// Preview adding an empty FBD program (like 程序 → 新建程序); --to writes a copy.
    ///
    /// The program goes after the last PROGRAM directly under FBD程序, with the next program
    /// number, one arith id and two run units. Fill it with `apu add-blocks` (or give a spec
    /// `"new_program": {"cycle": 10}` there to do both in one copy), then compile in the editor.
    AddProgram {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Explicit station directory holding apu/ and rdb/, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Program name (ASCII letters, digits, '_'), e.g. the point group it serves.
        #[arg(long)]
        name: String,
        /// Run period in base cycles (10 × 50 ms = 500 ms, the editor default).
        #[arg(long, default_value_t = 10)]
        cycle: u32,
        /// Program group (程序组) under FBD程序 to put it in; created when missing.
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview creating FBD program groups and/or moving programs into them; --to writes a copy.
    ProgramGroup {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Explicit station directory holding apu/, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// New program group under FBD程序; repeatable.
        #[arg(long = "add", value_name = "GROUP")]
        add: Vec<String>,
        /// Put an existing program into a group, `PROGRAM:GROUP`; repeatable.
        #[arg(long = "place", value_name = "PROGRAM:GROUP")]
        place: Vec<String>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview creating an ST or FBD subprogram (子程序), or editing an ST one, in the project
    /// subprogram library (工程子程序库, Cfg/apu); --to writes a copy.
    ///
    /// The spec is UTF-8 JSON: {"name": "LPF", "create": "ST", "inputs": [{"name": "INPUT", "type":
    /// "REAL", "initial": 0}, …], "outputs": [...], "temps": [...], "source": "ST code" | "source_file":
    /// "lpf.st"}. Omit "create" to edit an existing ST subprogram; a list that is given replaces that
    /// section (list order = pin order), an omitted one stays. Types: REAL/模拟量, INT/整型量, BOOL/开关量;
    /// per variable also "retain" (保持) and "comment". Names are checked against the editor's reserved
    /// words (IN is one) and the ST code against its declarations (undeclared names, a read VAR_OUTPUT
    /// — 输出变量不可读 —, a written VAR_INPUT, IF/END_IF balance); errors block --to. The result is the
    /// uncompiled form (compiled blocks of an older version are dropped): compile it in 工程子程序管理器,
    /// then activate it in the station (激活子程序) and compile there. Station copies are not touched.
    ///
    /// "create": "FBD" makes an FBD subprogram from "blocks" (same block spec as add-blocks; pins
    /// take constants, "$VAR" for a variable of the subprogram, or {"from": "id", "out": n}); the
    /// blocks run in the order given. Needs --system-dir. No library compile is needed afterwards:
    /// activate it with `apu activate`.
    ///
    /// {"name": "THALM", "comment": "line 1\nline 2"} alone changes only the subprogram's 注释 (the
    /// editor's mouse-over text of an instance) in the library and in every station that activated
    /// it — instances stay, nothing to re-activate.
    Subprogram {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Subprogram spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// UWin `System` directory with Dodef_0.sfb (block type names); needed for FBD blocks.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview activating (激活子程序) a compiled library subprogram in a station; --to writes a copy.
    ///
    /// Copies the subprogram from the library (Cfg/apu) into DataNN/apu the way the algorithm
    /// manager does: a new station POU number, a new arith id, the compiled blocks as they are.
    /// The library version must be compiled (工程子程序管理器 → compile). Then insert an instance
    /// with `apu add-blocks` ("type": the subprogram name), link it with `apu edit`, and compile
    /// the copy in the editor (F9).
    Activate {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Station directory, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Subprogram name in the library.
        #[arg(long)]
        name: String,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Static checks over every FBD program: known pitfalls such as a PID AM pin wired to its own
    /// output, unbounded MUX5 selectors, TON delays counted in cycles, multiple writers (read-only).
    ///
    /// Findings are `warn` (very likely a defect) or `info` (worth knowing / may be intentional).
    /// Record-point names come from the project point table; `--system-dir` names the block types
    /// (the rules fall back to the stable library ids when it is missing). The rules and their
    /// reasoning are listed in local notes §11.
    Lint {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb, used to name block types.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// Only programs whose name contains this text (case-insensitive); repeatable.
        #[arg(long, value_name = "NAME")]
        pou: Vec<String>,
        /// Only findings of this rule id; repeatable (see the rule list in the docs).
        #[arg(long, value_name = "RULE")]
        rule: Vec<String>,
        /// Lowest severity to show.
        #[arg(long, value_enum, default_value_t = LintLevel::Info)]
        level: LintLevel,
    },
    /// Run FBD programs offline against scripted record-point values and watch the result (read-only).
    ///
    /// A cycle-by-cycle evaluator for the logic around the controllers: selectors, ratios, clamps,
    /// alarms, filters, accumulators, motor/valve command logic. Modelled as the vendor texts describe: MOVE
    /// ALGFX AND6 OR6 MULADD MUX5 CMPR TON DELAY SUMX LTCH AVLMT (offline model), PID1 (the controller algorithm), DVDRV (manual mode) and
    /// function-block instances such as MotorA. NOT modelled (outputs are unknown, shown as `?`, and propagate):
    /// Blocks outside the modelled list. There is no plant: a PID output does not move PV.
    /// TON PT counts cycles.
    /// Programs and blocks run in the order of their ArithID.def run units; a program with period n
    /// runs every n-th base cycle. Record points nobody set read as 0 and are listed at the end.
    ///
    /// Example: snet apu sim CS01 --pou CALC --set TAG1001_EN=1 --set TAG1001_K=2.6
    /// --set LOOP01_F=10 --at 30s:LOOP01_F=20 --seconds 60 --every 5s --watch TAG0110_SV
    Sim {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb (names block types in the notes).
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// Programs to run: name substring, repeatable. Omit to run every program.
        #[arg(long, value_name = "NAME")]
        pou: Vec<String>,
        /// Simulated time.
        #[arg(long, default_value_t = 60.0)]
        seconds: f64,
        /// Record interval: 1s, 500ms, 2m, or 10t (base cycles).
        #[arg(long, default_value = "1s")]
        every: String,
        /// A point that holds this value from the start, `TAG=VALUE`; repeatable.
        #[arg(long = "set", value_name = "TAG=VALUE")]
        sets: Vec<String>,
        /// A point that changes later, `TIME:TAG=VALUE` (30s:TAG0202=8); repeatable.
        #[arg(long = "at", value_name = "TIME:TAG=VALUE")]
        ats: Vec<String>,
        /// JSON scenario: {"set": {"TAG": 1.0}, "events": [{"at": "30s", "set": {"TAG": 2.0}}]}.
        #[arg(long, value_name = "FILE")]
        scenario: Option<PathBuf>,
        /// What to record: `TAG`, `POU:#N.outK` (block output), `POU:#N.inK` (what the block read, EN = in1)
        /// or `POU:#N.NAME` (a variable of the function-block instance #N, e.g. `PRG003:#1.DS`); repeatable.
        /// Default: every record point the selected programs write.
        #[arg(long = "watch", value_name = "SPEC")]
        watches: Vec<String>,
        /// Execution order.
        #[arg(long, value_enum, default_value_t = SimOrder::Unit)]
        order: SimOrder,
        /// Order of the blocks inside a function block (MotorA...). `file` is verified against the vendor simulation.
        #[arg(long = "fb-order", value_enum, default_value_t = SimFbOrder::File)]
        fb_order: SimFbOrder,
        /// How DVDRV's DOT timeout is counted. `seconds` is verified against the vendor simulation.
        #[arg(long = "dot-unit", value_enum, default_value_t = SimDot::Seconds)]
        dot_unit: SimDot,
        /// How DELAY Q1 is read. `current` matches the vendor simulation; `previous` is ruled out (comparison only).
        #[arg(long = "delay-q1", value_enum, default_value_t = SimDelay::Current)]
        delay: SimDelay,
        /// Also write the samples as CSV.
        #[arg(long, value_name = "FILE")]
        export: Option<PathBuf>,
    },

    /// Simulate station FBD programs separately and freeze sampled behavior as apu test JSON.
    /// Status inputs use TAG.QUALITY / TAG.ALARM. Read/write points get explicit
    /// initial values and two warmup scans. Preview by default. Only --out creates
    /// a new suite directory outside the project.
    GenerateTests {
        directory: PathBuf,
        /// Only this station (default: all DataNN stations).
        #[arg(long)]
        data_directory: Option<String>,
        /// Exact program name.
        #[arg(long)]
        pou: Option<String>,
        #[arg(long)]
        system_dir: Option<PathBuf>,
        /// Bound the number of attempted scenarios per program (3..128).
        #[arg(long, default_value_t = 32)]
        max_cases: usize,
        #[arg(long)]
        out: Option<PathBuf>,
    },

    /// Run scripted tests of a project's algorithms from a JSON spec file (read-only).
    ///
    /// The spec lives next to the project, not in this repository: it sets points, schedules changes,
    /// attaches first-order plants (a valve opening that moves a flow, with lag and dead time) so loops
    /// close, runs the offline simulator and checks what the project's programs produce. Exit status 1
    /// when a test fails. Format: see local notes §16.
    ///
    /// Example: snet apu test CS01 example.tests.json --system-dir System
    Test {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// The JSON spec file.
        spec: PathBuf,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// Only tests whose name contains this text (case-insensitive).
        #[arg(long, value_name = "TEXT")]
        only: Option<String>,
        /// Write one CSV per test (every base cycle of the checked and "watch"ed points) into this directory.
        #[arg(long, value_name = "DIR")]
        export: Option<PathBuf>,
    },

    /// Semantic diff of two projects' FBD programs and point tables (read-only).
    ///
    /// For the edit-a-copy workflow: `apu diff <ORIGINAL> <COPY>` shows exactly what `apu edit` /
    /// `apu add-blocks` / `project edit-points` changed. Programs are matched by name, blocks by their
    /// `#N`; an input pin is compared by its effective source (a wire into it, else constant / point
    /// name / open), so renumbered points and link ids do not show up. Canvas positions are ignored
    /// unless `--layout`. Not compared: run-unit numbers, structctl.db, eng0000*.prj, hashes.
    Diff {
        /// Project root of the "before" side.
        before: PathBuf,
        /// Project root of the "after" side.
        after: PathBuf,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb, used to name block types and pins.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// Only programs whose name contains this text (case-insensitive); repeatable.
        #[arg(long, value_name = "NAME")]
        pou: Vec<String>,
        /// Also report moved blocks and labels.
        #[arg(long)]
        layout: bool,
        /// Skip the record-point table comparison.
        #[arg(long)]
        no_points: bool,
        /// Exit with status 1 when the two sides differ (like `git diff --exit-code`).
        #[arg(long)]
        exit_code: bool,
    },

    /// List every block pin bound to a record point: who reads it and who writes it (read-only).
    ///
    /// The offline version of the algorithm manager "查找变量引用". A query is a tag
    /// (case-insensitive, exact), or `0x1400071` for a raw InfoID the point table lacks.
    /// `--contains` matches substrings of the tag or its comment. Pictures (.pic) and history
    /// are not searched: a point with no algorithm reference may still be used by an HMI.
    Xref {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Tag(s) or `0x<InfoID>`.
        #[arg(required = true, value_name = "TAG")]
        tags: Vec<String>,
        /// Match substrings of the tag or comment instead of the whole tag.
        #[arg(long)]
        contains: bool,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb, used to name block types.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
    },
    /// Operator faceplates (read-only model, nothing is sent): every PID1 / MVDRV / DVDRV block
    /// and motor- / valve-like function-block instance, its pins mapped to record points, and
    /// the writes each operation would make (setpoint, manual output, auto/manual, start/stop …).
    ///
    /// Without `--target` one row per object; `--target TEXT` (tag, program or `S0_x_n`
    /// substring) shows pins and operations.
    Faceplates {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Only this kind.
        #[arg(long, value_enum)]
        kind: Option<FaceplateKind>,
        /// Detail for objects whose tag, program, label or popup symbol contains this text.
        #[arg(long, value_name = "TEXT")]
        target: Option<String>,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb, used to name block types.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
    },
    /// Redraw FBD programs as SVG so the 程序画面 can be printed (read-only).
    ///
    /// The vendor algorithm manager has no print command in the shipped build, so this
    /// redraws the program canvas from `DataNN/apu/CtrlPrjSrc.iec`: blocks and pins,
    /// constants, record-point tags, wires and comment boxes. `--page A3` puts each
    /// program on one sheet; `--tile A3` splits it into A3 pages at 1:1 for printing and
    /// taping together. The SVG is vector output, so it also prints to PDF.
    Render {
        /// UWin engineering-project root.
        directory: PathBuf,
        /// Program (POU) name substring; repeatable. Omit to render every POU.
        #[arg(long, value_name = "NAME")]
        pou: Vec<String>,
        /// SVG file (one program) or folder (several programs).
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
        /// Station directory holding apu/, e.g. Data01 (default: Data01, else the first).
        #[arg(long, value_name = "DIR")]
        data_directory: Option<String>,
        /// UWin `System` directory with Dodef_*.sfb, used to name block types.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Controller platform number picking `FBDPlat_<n>.cnf` (100 = UW500a).
        #[arg(long, default_value_t = 100)]
        platform: u16,
        /// 1.0 renders at the editor's 100 % zoom; larger values enlarge the print.
        #[arg(long, default_value_t = 1.0)]
        scale: f64,
        /// Fit each program on one sheet of this paper (a4/a3/a2/a1/a0, `-portrait`).
        #[arg(long, value_name = "SIZE", conflicts_with = "tile")]
        page: Option<String>,
        /// Split each program into pages of this paper at 1:1 (`<program>-r1c1.svg`).
        #[arg(long, value_name = "SIZE")]
        tile: Option<String>,
        /// Do not resolve record points to tag names.
        #[arg(long)]
        no_tags: bool,
        /// Omit the program heading and the name/cycle band.
        #[arg(long)]
        no_header: bool,
    },
}

#[derive(ClapArgs)]
pub struct SnetPicArgs {
    #[command(subcommand)]
    pub command: SnetPicCommand,
}

#[derive(Subcommand)]
pub enum SnetPicCommand {
    #[command(flatten)]
    ProcessViews(process::PictureTools),
    #[command(flatten)]
    Analysis(picture_analysis::AnalysisCommand),
    #[command(flatten)]
    Spatial(picture_scene::SceneCommand),
    /// Find tag and panel references. Optionally export one annotated SVG.
    Find {
        #[command(flatten)]
        source: IndexSource,
        #[arg(long)]
        tag: String,
        /// Picture key from the result, e.g. Data63/P_MAIN.
        #[arg(long)]
        picture: Option<String>,
        #[arg(long, requires = "picture")]
        out: Option<PathBuf>,
    },
    /// Redraw a picture as SVG from the parsed `.pic` objects and `.dtx` widget records.
    ///
    /// The result is an approximation for reviewing layout, colours and bindings without the
    /// vendor editor: live values show as 88.8, system window controls (alarm list, toolbar)
    /// as dashed placeholders. Hover an element in a browser to see its point link / action.
    Render {
        /// `.pic` file (encrypted, or the text written by `project-file-decode`).
        picture: PathBuf,
        /// SVG file to write.
        destination: PathBuf,
        /// Widget records; default: the `.dtx` next to the picture, if present.
        #[arg(long, value_name = "FILE")]
        dtx: Option<PathBuf>,
        /// Folder holding the gallery images; default: `Gallery` next to the picture.
        #[arg(long, value_name = "DIR")]
        gallery: Option<PathBuf>,
        /// Assume a point value for value-mapped text (`<r_st>` tables); repeatable.
        /// `--point CN_En.AV=1` draws the English side of bilingual labels.
        #[arg(long = "point", value_name = "NAME=VALUE", value_parser = parse_point_value)]
        points: Vec<(String, f64)>,
    },
    /// Preview picture-level edits of the operator station's pictures (`DataNN/pic`); --to writes
    /// a verified new project copy. NOT verified against a vendor picture-editor save.
    ///
    /// The spec is UTF-8 JSON {"ops": [...]}: `{"op":"new_picture","name":"P","kind":"popup",
    /// "group":"G","width":400,"height":300[,"position":[3,20],"comment":"..."]}` (kind popup|main;
    /// main goes to Root), {"op":"delete_picture","name":"P"[,"check_references":false]},
    /// {"op":"rename_picture","from":"A","to":"B"[,"update_references":false]},
    /// {"op":"copy_picture","from":"A","to":"B","group":"G"}, {"op":"move_picture","name":"A",
    /// "group":"G"}, {"op":"add_group","parent":"Root","name":"G"}, {"op":"delete_group","name":
    /// "G"} (its pictures go with it), {"op":"rename_group","from":"G","to":"H"},
    /// {"op":"set_startup","name":"P"}, {"op":"set_order","names":["A","B"]}.
    ///
    /// Layout ops use unique numeric instance ids from pic scene. Move only disjoint subtrees:
    /// {"op":"move_object","picture":"P","object":101,"dx":10,"dy":0},
    /// `{"op":"move_objects","picture":"P","objects":[101,102],"dx":0,"dy":20}`,
    /// {"op":"restyle","picture":"P","object":101,"style":{"fill":255,"line_width":2}},
    /// {"op":"add_shape","picture":"P","shape":{"kind":"rect","x":10,"y":20,"width":80,"height":40}}.
    /// Shapes: rect/ellipse, text (also specify text), line (x1,y1,x2,y2). Default parent: canvas.
    ///
    /// Other object-level ops: `object` is an instance id or a 屏显名称 (7:191).
    /// {"op":"set_link","picture":"P","object":101,"prop":10256,"expression":"TAG_A.AV"},
    /// {"op":"clear_link","picture":"P","object":"name","prop":10257},
    /// {"op":"delete_object","picture":"P","object":101} removes the subtree and its .dtx records.
    /// {"op":"replace_appearance","picture":"P","object":101,"from_id":102,"dx":0,"dy":0,"behind":103}
    /// copies a static sibling gallery at the target origin plus optional offsets, retaining
    /// target identity, tooltip and events. Optional behind places it just below a sibling.
    /// {"op":"clear_events","picture":"P","object":101},
    /// {"op":"set_value","picture":"P","object":101,"prop":100,"value":"切除"},
    /// {"op":"clone_object","picture":"P",["from_picture":"Q",]"from_id":101,
    ///  "parent":1, "dx":10, "dy":20, "width":80, "height":40} (children, links and
    ///  events come along; new instance ids are allocated like the editor),
    /// {"op":"set_event_target","picture":"P","object":101,"event":"left_down",
    ///  "target":"TAG_RUN.AV","value":1,["method":"preset"|"add"|"sub"|…]} — rewrites the
    ///  numeric action's method, target and optional operand. Preserves confirmation
    ///  and operand type. Dialog actions are unsupported. Omit value for "not".
    ///
    /// To change one open-picture action, use a numeric instance id, event,
    /// expected old picture and existing destination. For example,
    /// {"op":"set_popup_target","picture":"Main","object":42,"event":"left_down","from":"Old","target":"New"}.
    Edit {
        /// Project root (holds the `DataNN` folders).
        project: PathBuf,
        /// Folder with `pic/`, e.g. `Data63`; needed only if several have one.
        #[arg(long, value_name = "DATANN")]
        data: Option<String>,
        /// Picture ops (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Explain a picture: every object type, property, event and action it uses, with the
    /// vendor names (`Language/0/14.ini`) and whether `render` draws the property.
    ///
    /// `--object NAME` lists one object's properties (name = `7:191` substring, or its id).
    /// Events and actions are decoded: the assignment method, its target and the delay
    /// (50 ms per unit), so a button reads as "赋值 TAG.AV ← 预设值 1, then 预设值 0 after 2000 ms".
    Props {
        /// `.pic` file (encrypted, or the decoded text); `.glr` gallery libraries work too.
        picture: PathBuf,
        /// UWin `System` directory; names come from `../Language/0/14.ini` and `15.ini`.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Only this object (name substring or instance id).
        #[arg(long, value_name = "NAME")]
        object: Option<String>,
    },
    /// Check a picture expression (简单表达式 / the script-type link text) and optionally
    /// evaluate it with given values (read-only; nothing is written).
    ///
    /// Assignments in the expression (`TAG.AV=2`) are reported, never performed.
    Expr {
        /// The expression, e.g. `.AM==1` or `(1- .QS)+(.ALARM)`.
        expression: String,
        /// Parse as the script-link dialect (tabs/newlines, IF…THEN…ELSE…END IF) instead of
        /// the strict simple-expression grammar.
        #[arg(long)]
        script: bool,
        /// Template-instance tag that `.ATTR` items resolve against, e.g. `P1001`.
        #[arg(long, value_name = "TAG")]
        instance: Option<String>,
        /// Value of an item for evaluation: `TAG.ATTR=value` (`TAG=value` means `.AV`);
        /// repeatable. Without any, the expression is only parsed.
        #[arg(long = "set", value_name = "ITEM=VALUE")]
        values: Vec<String>,
    },
    /// List the operator-station picture project: startup picture, picture groups (main /
    /// popup, size, id), window templates (`.wtx`), runtime settings INI files and the
    /// gallery libraries (`Gallery/*/*.glr`).
    Project {
        /// Project root (holds the `DataNN` folders).
        project: PathBuf,
        /// Folder with `pic/`, e.g. `Data63`; needed only if several have one.
        #[arg(long, value_name = "DATANN")]
        data: Option<String>,
        /// Also list every gallery item.
        #[arg(long)]
        gallery: bool,
    },
}

#[derive(ClapArgs)]
pub struct DoctorArgs {
    /// Receiver definition, repeatable (each one is probed): same `key=value;...`
    /// spec as `snet web --connector` (id, name, bind, groups, interface, senders).
    #[arg(long = "connector", value_name = "SPEC")]
    pub connector_specs: Vec<String>,
    /// Local IPv4 of the DCS network card; overrides every connector's interface.
    #[arg(long)]
    pub interface_address: Option<std::net::Ipv4Addr>,
    /// Multicast group to join; repeatable (overrides every connector's groups).
    #[arg(long = "group", value_name = "IP")]
    pub groups: Vec<std::net::Ipv4Addr>,
    /// Only accept datagrams from this source IP (repeatable; overrides every connector's filter).
    #[arg(long = "allowed-sender", value_name = "IP")]
    pub allowed_senders: Vec<std::net::Ipv4Addr>,
    /// UDP bind address for the probe generated from `--interface-address`.
    #[arg(long, default_value = "0.0.0.0:46286")]
    pub bind: String,
    /// Seconds to listen on each connector.
    #[arg(long, default_value_t = 5)]
    pub seconds: u64,
    /// Skip the per-NIC byte/packet counters.
    #[arg(long)]
    pub no_nic_stats: bool,
    /// Print the report as JSON instead of the text view.
    #[arg(long)]
    pub json: bool,
}

#[derive(ClapArgs)]
pub struct SnetWebArgs {
    /// Receiver definition, repeatable: semicolon-separated `key=value` pairs
    /// (`id`, `name`, `bind`, `groups`, `interface`, `senders`, `project-id`,
    /// `special-marker`, `stale`, `history`). Omitted fields use the defaults
    /// (four SNet groups, port 46286, any project ID).
    #[arg(long = "connector", value_name = "SPEC")]
    pub connector_specs: Vec<String>,
    /// HTTP listen address (default 127.0.0.1:8898).
    #[arg(long)]
    pub listen: Option<String>,
    /// SQLite database path for the I/O buffer.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
    /// Print AS/QS transitions as JSON lines on stdout.
    #[arg(long)]
    pub events: bool,
    /// Open an existing database read-only and skip migrations.
    #[arg(long)]
    pub no_migrate: bool,
    /// UWin project folder: channel ranges, channel labels (board, signal, tag, comment)
    /// and the receiver's project ID come from it.
    #[arg(long, value_name = "DIR")]
    pub project: Option<PathBuf>,
    /// This PC's DCS NIC address. Without `--connector` it creates one read-only receiver
    /// from the project: default port and groups, the project's ID. Omitted = 0.0.0.0
    /// (unreliable on multi-NIC hosts).
    #[arg(long, value_name = "IP")]
    pub interface_address: Option<String>,
    /// Only accept datagrams from this source IP (repeatable; only for the receiver made by
    /// --project/--interface-address; use `senders=` in --connector otherwise).
    #[arg(long = "allowed-sender", value_name = "IP")]
    pub allowed_senders: Vec<String>,
    /// Manual channel-scale override, repeatable: `packed_index:low:high:invert`.
    #[arg(long = "point-scale", value_name = "INDEX:LOW:HIGH:INVERT")]
    pub point_scales: Vec<String>,
    /// Manual module-info override, repeatable: `station:module[:model[:signal]]`.
    #[arg(long = "io-module", value_name = "STATION:MODULE[:MODEL[:SIGNAL]]")]
    pub io_module_specs: Vec<String>,
    /// Manual channel-label override, repeatable: `station:module:channel:tag[:name]`.
    #[arg(long = "io-label", value_name = "STATION:MODULE:CHANNEL:TAG[:NAME]")]
    pub io_label_specs: Vec<String>,
    /// Log output format written to stderr.
    #[arg(long, value_enum, default_value_t = snet_web::logging::LogFormat::Compact)]
    pub log_format: snet_web::logging::LogFormat,

    // ---- 写值 API（默认关闭；配齐才挂载 /api/write/*）----
    /// 开启写值 API（还需 --controller、--project-id、--src-ip、--allow 与 SNET_WRITE_TOKEN）
    #[arg(long)]
    pub enable_write: bool,
    /// 写值目标主控制器，例如 198.51.100.4
    #[arg(long, value_name = "IP")]
    pub controller: Option<std::net::Ipv4Addr>,
    /// 工程 ID，例如 0x0123456789ABCDEF
    #[arg(long, value_name = "0x...", value_parser = parse_hex_or_dec_u64)]
    pub project_id: Option<u64>,
    /// 写值源地址（本机在 DCS 网段的地址），例如 192.0.2.240
    #[arg(long, value_name = "IP")]
    pub src_ip: Option<std::net::Ipv4Addr>,
    /// 可写点：index:位号:下限:上限，可重复
    #[arg(long = "allow", value_name = "INDEX:TAG:MIN:MAX")]
    pub allow: Vec<String>,
    /// 把所有 AO 输出模件（工程推导或 --io-module 指定的 signal 以 AO 开头）的
    /// 已接线通道都加入可写白名单（量程默认 0..100，线性映射到 4–20 mA；显式 --allow 优先）
    #[arg(long)]
    pub allow_ao: bool,
    /// 把工程里面板操作（PID 设定/输出/参数等）会写的**浮点**点按其工程量程加入白名单，
    /// 供 `/api/v2` 的操作使用（需要 --project）。整型点（启停脉冲、手自动）
    /// 的写值编码尚未现场验证，不会加入，也会被 HMI 写值通道拒绝。
    #[arg(long)]
    pub allow_faceplates: bool,
    /// 写值审计日志（JSONL）
    #[arg(long, value_name = "PATH")]
    pub audit: Option<PathBuf>,
    /// 两次写之间的最小间隔（毫秒）
    #[arg(long, default_value_t = 800)]
    pub min_interval_ms: u64,
}

fn parse_hex_or_dec_u64(text: &str) -> Result<u64, std::num::ParseIntError> {
    let text = text.trim();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => text.parse(),
    }
}

#[derive(ClapArgs)]
pub struct SnetHistoryArgs {
    #[command(subcommand)]
    pub command: SnetHistoryCommand,
}

#[derive(Subcommand)]
pub enum SnetHistoryCommand {
    /// Multi-point history with operation markers. Optionally create a standalone HTML file.
    Plot {
        #[command(flatten)]
        window: DiagnosticWindow,
        #[arg(long = "point", required = true)]
        points: Vec<String>,
        /// New HTML file. Omit for data only.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Time-grid statistics, changes, gaps and continuous unchanged intervals.
    Analyze(AnalysisArgs),
    /// Raw QS transitions, including transitions without a value change.
    Quality(AnalysisArgs),
    /// Compare daily summaries over the requested window.
    Compare(AnalysisArgs),
    /// List the history day files, the recording groups/periods from `his/hdb.cfg` and the
    /// recorded points.
    Info {
        /// Project root (holds `ProjectCfg.cfg` and the `DataNN` folders).
        project: PathBuf,
        /// Operator-station folder holding `hdata/`, e.g. `Data63`; needed only if several do.
        #[arg(long, value_name = "DATANN")]
        data: Option<String>,
    },
    /// Print or export recorded samples (times in local time).
    ///
    /// Without `--step` the rows are the stored change points (each value as recorded, plus
    /// every 200-slot chunk boundary). `--step` queries a fixed grid the way the vendor history
    /// reader does: step hold (linear for interpolated chunks), and **no rows across a gap
    /// longer than one sample period** (`--fill hold` keeps holding instead). `--mode` turns
    /// each `--step` interval into a statistic (average/max/min/span difference).
    Query {
        /// Project root (holds `ProjectCfg.cfg` and the `DataNN` folders).
        project: PathBuf,
        /// Point tag, e.g. `TAG0601`; repeatable. Default: every recorded point.
        #[arg(long = "point", value_name = "TAG")]
        points: Vec<String>,
        /// Start time: local `2026-11-11 08:00[:00]` or RFC 3339.
        #[arg(long, value_name = "TIME")]
        from: Option<String>,
        /// End time (inclusive), same format as `--from`.
        #[arg(long, value_name = "TIME")]
        to: Option<String>,
        /// One row every N seconds (vendor grid query; see `--fill` and `--mode`).
        #[arg(long, value_name = "SECONDS")]
        step: Option<u32>,
        /// What each `--step` row holds: the value at the grid time (`data`) or a statistic
        /// over `[t, t+step)`: `avg`, `max`, `min`, `prespan` (first − last), `nextspan`
        /// (last − first). Statistics need `--step`.
        #[arg(long, value_enum, default_value_t = HistoryMode::Data)]
        mode: HistoryMode,
        /// Gaps between chunks longer than one sample period: `gap` leaves them empty like the
        /// vendor reader, `hold` repeats the last value across them (the pre-2026-11-19
        /// behaviour). Only for `--mode data`.
        #[arg(long, value_enum, default_value_t = HistoryFill::Gap)]
        fill: HistoryFill,
        /// Write all rows to .csv or .json (by extension) instead of printing.
        #[arg(long, value_name = "PATH")]
        export: Option<PathBuf>,
        /// Rows printed in text mode (the export always has all rows).
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Operator-station folder holding `hdata/`, e.g. `Data63`; needed only if several do.
        #[arg(long, value_name = "DATANN")]
        data: Option<String>,
    },
    /// Preview editing the history recording configuration (`DataNN/his/hdb.cfg`, optionally
    /// `Cfg/dl.db` display limits); --to writes a new project copy. NOT verified against a
    /// vendor history-tool save (experiment copies only).
    ///
    /// The spec is UTF-8 JSON {"ops": [...], "dl_ops": [...]}. `ops` (hdb.cfg, each tagged "op"):
    /// add_period {"seconds"}, delete_period {"index"}, add_group {"name","period"},
    /// rename_group {"index","name"}, delete_group {"index"}, add_point {"station","packed",
    /// "group","qs_follow","precision"}, remove_point {"station","packed"}, set_point_group
    /// {"station","packed","group"}, set_point_qs_follow {"station","packed","on"},
    /// set_point_precision {"station","packed","precision"}, set_file_keep {"keep": days|null},
    /// set_save_path {"path"}. `dl_ops` (Cfg/dl.db): {"op":"set","info_id","max","min"} and
    /// {"op":"remove","info_id"}. Station and packed index are the numbers `project inspect`
    /// prints (station = ID, so Data01 is 0).
    ConfigEdit {
        /// Project root (holds `ProjectCfg.cfg` and the `DataNN` folders).
        project: PathBuf,
        /// Operator-station folder holding `his/hdb.cfg`, e.g. `Data63`.
        #[arg(long, value_name = "DATANN", default_value = "Data63")]
        data: String,
        /// Edit spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
}

/// Object kinds of `snet apu faceplates`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FaceplateKind {
    /// PID1 loops.
    Pid,
    /// MVDRV actuators (the vendor drive panel).
    Mvdrv,
    /// DVDRV blocks.
    Dvdrv,
    /// Function-block instances with SR1/SP1 (MotorA-like).
    Motor,
    /// Valve-like function-block instances.
    Valve,
}

/// Row content of `snet history query --step`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HistoryMode {
    /// Value at each grid time.
    Data,
    /// Average of the per-slot values in the interval.
    Avg,
    /// Largest stored sample in the interval (row time = its time).
    Max,
    /// Smallest stored sample in the interval (row time = its time).
    Min,
    /// First slot minus last slot of the interval.
    Prespan,
    /// Last slot minus first slot of the interval.
    Nextspan,
}

/// Gap handling of `snet history query --step --mode data`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HistoryFill {
    /// No rows across a gap longer than one sample period (vendor reader).
    Gap,
    /// Repeat the last value across every gap.
    Hold,
}

#[derive(ClapArgs)]
pub struct SnetEventsArgs {
    #[command(subcommand)]
    pub command: SnetEventsCommand,
}

/// Which event log to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EventKind {
    /// Operation log `OP_*.dat` (操作事件: logins, pictures opened, values written …).
    Op,
    /// System-event log `SY_*.dat` (系统事件 reported by the controllers).
    Sys,
    /// Both, merged by time.
    All,
}

#[derive(Subcommand)]
pub enum SnetEventsCommand {
    /// List the event-log files with their record counts and time ranges.
    Info {
        /// Project root (holds `ProjectCfg.cfg` and the `Event` folder).
        project: PathBuf,
    },
    /// Print or export events in time order (local time, with milliseconds).
    ///
    /// Event names (模块/对象/操作 and the controller event text) come from the UWin install;
    /// pass its `System` folder with `--system-dir`, otherwise the codes are printed.
    /// System-event times before 2001 are controller uptime (the controller was not
    /// time-synced yet) and are flagged.
    Query {
        /// Project root (holds `ProjectCfg.cfg` and the `Event` folder).
        project: PathBuf,
        #[arg(long, value_enum, default_value_t = EventKind::All)]
        kind: EventKind,
        /// Start time: local `2026-11-11 08:00[:00]` or RFC 3339.
        #[arg(long, value_name = "TIME")]
        from: Option<String>,
        /// End time (inclusive), same format as `--from`.
        #[arg(long, value_name = "TIME")]
        to: Option<String>,
        /// Keep only events whose text or name contains this (case-insensitive).
        #[arg(long, value_name = "TEXT")]
        grep: Option<String>,
        /// UWin `System` directory (InfoEvent_0.ini; `../Language/0/7.ini`) for event names.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// Write all rows to .csv or .json (by extension) instead of printing.
        #[arg(long, value_name = "PATH")]
        export: Option<PathBuf>,
        /// Rows printed in text mode, newest kept (the export always has all rows).
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
}

/// `NAME=VALUE` for `snet pic render --point`.
fn parse_point_value(text: &str) -> Result<(String, f64), String> {
    let (name, value) = text
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=VALUE, got {text:?}"))?;
    let value = value
        .trim()
        .parse()
        .map_err(|_| format!("{value:?} is not a number"))?;
    Ok((name.trim().to_owned(), value))
}

#[derive(ClapArgs)]
pub struct SnetProjectArgs {
    #[command(subcommand)]
    pub command: SnetProjectCommand,
}

#[derive(Subcommand)]
pub enum SnetProjectCommand {
    /// Survey picture styles and point naming conventions in this project, without inferring roles.
    Profile {
        project: PathBuf,
        /// Optional System directory for the point catalogs.
        #[arg(long)]
        system_dir: Option<PathBuf>,
    },
    /// Recheck an offline copy. Compare with --baseline to select changed stations only.
    /// SNET_APU_TEST_DIR selects trusted DataNN/*.json and Cfg/*.json apu test cases.
    /// Failed checks return a nonzero exit code. Review pending, skipped and warning checks.
    Verify {
        directory: PathBuf,
        #[arg(long)]
        baseline: Option<PathBuf>,
        #[arg(long)]
        system_dir: Option<PathBuf>,
    },
    /// Preview ordered offline edits, or export a backup, modified copy and review reports.
    ///
    /// The plan contains 1 to 32 steps. Each step uses the engineering preview
    /// format (points, program, structure, pictures, hardware or history).
    /// Renamed and deleted point names are scanned automatically. Include
    /// additional names in old_tags. A minimal example follows.
    /// `{"kind":"batch","steps":[{"kind":"points","station":"Data01","spec":{"set_points":[{"tag":"LV01","rename":"LV02"}]}}]}`
    Batch {
        project: PathBuf,
        /// UTF-8 JSON with steps and optional old_tags.
        #[arg(long)]
        spec: PathBuf,
        /// New package directory outside the source project. Omit for preview.
        #[arg(long)]
        to: Option<PathBuf>,
        #[arg(long)]
        system_dir: Option<PathBuf>,
    },
    /// Read cached operator values from curinfo.db, without connecting to a controller.
    Snapshot {
        #[command(flatten)]
        source: IndexSource,
        /// Exact point tag. Repeatable; defaults to all points.
        #[arg(long = "point")]
        points: Vec<String>,
    },
    /// Compare design data across two projects, ignoring live cache and history values.
    Diff {
        left: PathBuf,
        right: PathBuf,
        #[arg(long)]
        system_dir: Option<PathBuf>,
    },
    /// Summarize the combined engineering index and any partial coverage.
    Index(IndexSource),
    /// Audit hardware, program and picture consistency.
    Audit {
        #[command(flatten)]
        source: IndexSource,
        #[arg(long,value_parser=["all","pid","valve","motor","hardware","picture","apu"])]
        kind: Option<String>,
    },
    /// Inspect runtime and editing evidence under a project or parent directory.
    Current {
        #[arg(default_value = ".")]
        root: PathBuf,
        /// Explicit ProjectList.dat, otherwise look relative to SNET_UWIN_SYSTEM.
        #[arg(long)]
        project_list: Option<PathBuf>,
    },
    /// Discover offline project copies and their station versions.
    Versions { root: PathBuf },
    /// Compare offline copies to controller status frames in a capture.
    Match {
        root: PathBuf,
        #[arg(long)]
        capture: PathBuf,
    },
    /// Preview register-1 AV remapping; --to writes a verified new project copy.
    Remap {
        directory: PathBuf,
        /// Explicit hardware station directory, e.g. Data01 (not the CS2 name).
        #[arg(long)]
        data_directory: String,
        /// UTF-8 CSV/JSON: tag,station,module,channel,expected_register (optional).
        #[arg(long)]
        mapping: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview engineering-range edits (dev_v1.db/dev.db conversion); --to writes a verified copy.
    ///
    /// Only points whose conversion is already enabled are accepted. The controller uses the
    /// new range only after the copy is compiled and downloaded with the UWin tools.
    SetRange {
        directory: PathBuf,
        /// Explicit hardware station directory, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// `TAG:LOW:HIGH` in engineering units, e.g. `TAG0201:0:15`; repeatable.
        #[arg(long = "range", value_name = "TAG:LOW:HIGH", required = true)]
        ranges: Vec<snet_protocol::project_range::RangeEdit>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview adding/changing record points and point groups (DataNN/rdb); --to writes a copy.
    ///
    /// The spec is UTF-8 JSON: {"add_groups": ["NAME"], "rename_groups": [{"from","to"}],
    /// "add_points": [{"tag", "type": "float"|"int", "comment", "initial", "range": [lo, hi],
    /// "group", "alarm": true | "alarm_like": "TAG"}], "set_points": [{"tag", "rename",
    /// "comment", "initial", "group"}]}. New points take the lowest free packed index; reopen
    /// the copy in the UWin database tool, compile and download before use.
    ///
    /// NOT yet verified against a vendor save (unverified, experiment copies only): `delete_points`
    /// (tags, done first), `delete_groups` (names, done last, group must be empty) and
    /// `point_attributes` [{"tag", "unit": id|"symbol", "clear_unit", "retain", "feature",
    /// "alarm": {...}, "conversion": {"enabled","low","high","k1","k2","reverse"}}]. The report
    /// lists them under `unverified_operations`.
    EditPoints {
        directory: PathBuf,
        /// Explicit hardware station directory, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Edit spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// UWin `System` directory: `unit_0.ut` lets `point_attributes[].unit` be a symbol
        /// (e.g. "℃") and checks unit ids.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview station / project life-cycle edits (add / remove / rename station, rename project);
    /// --to writes a verified new copy. NOT verified against a vendor save.
    ///
    /// The spec is UTF-8 JSON {"ops": [...]}: {"op":"add_station","id":1,"station_type":100,
    /// "name":"CS2","comment":"","snet_address":6,"controllers":2} (control station; type 100 =
    /// UW500a; controllers 1 or 2), {"op":"add_station","operator":true,"name":"OS"} (operator
    /// station, always ID 62 / Data63), {"op":"remove_station","id":1[,"delete_operator_folder":
    /// true]} (a control station's whole DataNN folder is deleted from the copy),
    /// {"op":"rename_station","id":0,"name":"CS1","comment":"..."} and {"op":"rename_project",
    /// "name":"...","comment":"..."}. Operations run in order and see each other's result.
    Station {
        directory: PathBuf,
        /// Edit spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview generating a brand-new project skeleton; --to writes it to a new directory.
    /// NOT verified against a vendor save.
    ///
    /// The spec is UTF-8 JSON {"name":"P","comment":"","project_type":0,"stations":[{"id":0,
    /// "station_type":100,"name":"CS1","snet_address":4,"controllers":2},{"operator":true,
    /// "name":"OS"}],"link_files":true,"inter_stn_sync":false}; without "stations" the default
    /// is one UW500a control station CS1 plus the operator station OS. The project ID's high
    /// half is random (never read from the network adapter). `--template` harvests the lazily
    /// created root files (Cfg/Odb/General.cfg, Cfg/Ft.cfg, ...) read-only from an existing
    /// project and stamps them with the new project ID.
    New {
        /// New project spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// Existing project to take the lazily created root files from (read-only).
        #[arg(long, value_name = "PROJECT")]
        template: Option<PathBuf>,
        /// New directory (must not exist). Omit for a preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview editing a station's I/O hardware design (DataNN/cfg/DesignIO.cfg + CfgPos.cfg);
    /// --to writes a verified new copy. NOT verified against a vendor save.
    ///
    /// The spec is UTF-8 JSON {"ops": [...]} with ops add_module {"slot","board_type","terminal",
    /// "redundancy":"single|double|triple"[,"cabinet_position","poll_time"]}, delete_module
    /// {"slot"}, change_board {"slot","board_type"[,"terminal"]}, set_redundancy {"slot",
    /// "redundancy"[,"terminal"]}, set_terminal {"slot","terminal"}, set_poll_time {"slot",
    /// "poll_time"}, set_channel_signal {"slot","channel","signal_type"}, set_channel_blk
    /// {"slot","channel","signal_type","channel_module"}; each is tagged "op". The point database
    /// (`rdb/*.db`) is NOT written: the preview prints `affected_links` (points whose link
    /// breaks) and `rdb_requirements` (what the rdb side would have to do).
    HardwareEdit {
        directory: PathBuf,
        /// Station directory, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// Edit spec (JSON).
        #[arg(long, value_name = "FILE")]
        spec: PathBuf,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Preview or write a copy whose wire project ID matches another project.
    SetProjectId {
        directory: PathBuf,
        /// New 64-bit wire project ID, decimal or 0x-prefixed.
        #[arg(long)]
        id: String,
        /// New directory outside the source. Omit for a preview only.
        #[arg(long)]
        to: Option<PathBuf>,
        /// Only rewrite ProjectCfg.cfg (old behaviour); default rewrites every
        /// recognized copy and its CRC32 companion.
        #[arg(long)]
        project_cfg_only: bool,
    },
    /// Scan every recognized project-ID copy without changing anything.
    IdScan { directory: PathBuf },
    /// Show the project header and station table from `ProjectCfg.cfg` (read-only): name,
    /// comment, created/modified time, save counter, GPS clock server, and per station its
    /// folder, type (UW500a / operator station), SNet address, controllers and SNet work mode.
    Config {
        directory: PathBuf,
        /// UWin `System` directory: type names from `Info0.ini`, mode names from
        /// `../Language/0/0.ini`.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
    },
    /// List the I/O hardware design (`DataNN/cfg/DesignIO.cfg`): modules, boards, terminal
    /// bases, analog channel signal types, and the record points linked to each channel.
    ///
    /// Cross-checks every point's module/channel link against the design (missing module,
    /// channel out of range, float point on a digital board or the reverse). Read-only.
    Hardware {
        directory: PathBuf,
        /// Station directory, e.g. Data01 (default: every station with cfg/DesignIO.cfg).
        #[arg(long)]
        data_directory: Option<String>,
        /// Print one row per channel with its linked points.
        #[arg(long)]
        channels: bool,
        /// UWin `System` directory; board descriptions come from `../Setting/iominfo0.ini`.
        #[arg(long, value_name = "DIR")]
        system_dir: Option<PathBuf>,
    },
    /// Alarm configuration of the record points (`DataNN/rdb/alarm.db`, read-only): which points
    /// alarm, level, switch-alarm type or analog HH/H/L/LL/deviation limits and dead band.
    Alarms {
        directory: PathBuf,
        /// Station directory, e.g. Data01 (default: Data01, else the first with rdb/alarm.db).
        #[arg(long)]
        data_directory: Option<String>,
    },
    /// Preview changing a control station's SNet base address; --to writes a verified new copy.
    SetSnetAddress {
        directory: PathBuf,
        /// Station directory, e.g. Data01.
        #[arg(long)]
        data_directory: String,
        /// New SNet base address; redundant controllers use the following addresses.
        #[arg(long)]
        address: u8,
        /// New directory outside the source. Omit for a read-only preview.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Parse an engineering project without changing the database.
    Inspect {
        directory: PathBuf,
        /// UWin System/unit_0.ut (symbols) or an explicit ID-to-name unit.ini.
        #[arg(long, value_name = "PATH")]
        unit_catalog: Option<PathBuf>,
    },
    /// Parse an engineering project and make it active for its station.
    Import {
        directory: PathBuf,
        /// UWin System/unit_0.ut (symbols) or an explicit ID-to-name unit.ini.
        #[arg(long, value_name = "PATH")]
        unit_catalog: Option<PathBuf>,
    },
    /// List imported engineering projects.
    List,
    /// Query points from active engineering projects.
    Points {
        #[arg(long)]
        station: Option<String>,
        #[arg(long)]
        packed_index: Option<String>,
        #[arg(long)]
        info_id: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long, default_value_t = 100)]
        limit: u32,
        /// Export all returned rows to .csv or .json, inferred from the extension.
        #[arg(long, value_name = "PATH")]
        export: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_project_commands_and_global_output() {
        let inspect = Cli::try_parse_from([
            "snet",
            "project",
            "inspect",
            r"C:\projects\projectb",
            "--unit-catalog",
            r"C:\UWin\Setting\unit.ini",
        ])
        .expect("project inspect parses");
        assert!(matches!(
            inspect.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::Inspect { .. }
            })
        ));

        let points = Cli::try_parse_from([
            "snet",
            "project",
            "points",
            "--station",
            "0x02",
            "--packed-index",
            "0x2600",
            "--export",
            "points.csv",
            "--output",
            "json",
        ])
        .expect("project points parses");
        assert!(matches!(
            points.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::Points { .. }
            })
        ));
        assert!(matches!(points.output, OutputFormat::Json));
    }

    #[test]
    fn parses_apu_inspect_and_defaults_the_platform() {
        let cli = Cli::try_parse_from([
            "snet",
            "apu",
            "inspect",
            r"C:\projects\projectb",
            "--system-dir",
            r"C:\UWin\System",
            "--blocks",
            "--pou",
            "PRG020",
            "--output",
            "json",
        ])
        .expect("apu inspect parses");
        match cli.command {
            SnetCommand::Apu(SnetApuArgs {
                command:
                    SnetApuCommand::Inspect {
                        directory,
                        system_dir,
                        platform,
                        blocks,
                        pou,
                    },
            }) => {
                assert_eq!(directory, PathBuf::from(r"C:\projects\projectb"));
                assert_eq!(system_dir, Some(PathBuf::from(r"C:\UWin\System")));
                assert_eq!(platform, 100);
                assert!(blocks);
                assert_eq!(pou.as_deref(), Some("PRG020"));
            }
            _ => panic!("expected apu inspect"),
        }
        assert!(matches!(cli.output, OutputFormat::Json));

        let explicit = Cli::try_parse_from([
            "snet",
            "apu",
            "inspect",
            r"C:\projects\projectb",
            "--platform",
            "105",
        ])
        .expect("explicit platform parses");
        assert!(matches!(
            explicit.command,
            SnetCommand::Apu(SnetApuArgs {
                command: SnetApuCommand::Inspect { platform: 105, .. }
            })
        ));
    }

    #[test]
    fn parses_history_modes_and_the_read_only_operator_commands() {
        let history = Cli::try_parse_from([
            "snet", "history", "query", r"C:\p", "--step", "60", "--mode", "avg",
        ])
        .expect("history --mode parses");
        assert!(matches!(
            history.command,
            SnetCommand::History(SnetHistoryArgs {
                command: SnetHistoryCommand::Query {
                    step: Some(60),
                    mode: HistoryMode::Avg,
                    fill: HistoryFill::Gap,
                    ..
                }
            })
        ));
        assert!(
            Cli::try_parse_from(["snet", "history", "query", r"C:\p", "--fill", "hold"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["snet", "history", "query", r"C:\p", "--mode", "median"]).is_err()
        );

        let faceplates = Cli::try_parse_from([
            "snet",
            "apu",
            "faceplates",
            r"C:\p",
            "--kind",
            "pid",
            "--target",
            "P1001",
        ])
        .expect("apu faceplates parses");
        assert!(matches!(
            faceplates.command,
            SnetCommand::Apu(SnetApuArgs {
                command: SnetApuCommand::Faceplates {
                    kind: Some(FaceplateKind::Pid),
                    platform: 100,
                    ..
                }
            })
        ));

        assert!(matches!(
            Cli::try_parse_from(["snet", "project", "alarms", r"C:\p"])
                .expect("project alarms parses")
                .command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::Alarms {
                    data_directory: None,
                    ..
                }
            })
        ));

        let expr = Cli::try_parse_from([
            "snet",
            "pic",
            "expr",
            ".AM==1",
            "--instance",
            "P1001",
            "--set",
            "P1001.AM=1",
        ])
        .expect("pic expr parses");
        match expr.command {
            SnetCommand::Pic(SnetPicArgs {
                command:
                    SnetPicCommand::Expr {
                        expression,
                        script,
                        instance,
                        values,
                    },
            }) => {
                assert_eq!(expression, ".AM==1");
                assert!(!script);
                assert_eq!(instance.as_deref(), Some("P1001"));
                assert_eq!(values, ["P1001.AM=1"]);
            }
            _ => panic!("expected pic expr"),
        }
    }

    #[test]
    fn parses_snapshot_filters() {
        let cli = Cli::try_parse_from([
            "snet",
            "snapshot",
            "--connector-id",
            "snet-main",
            "--station",
            "2",
            "--packed-index",
            "0x1234",
            "--fresh-only",
            "--export",
            "latest.json",
        ])
        .expect("snapshot parses");
        assert!(matches!(
            cli.command,
            SnetCommand::Snapshot {
                fresh_only: true,
                ..
            }
        ));
    }

    #[test]
    fn parses_simulation_and_explicit_persist_replay() {
        let simulate = Cli::try_parse_from([
            "snet",
            "simulate",
            "--to",
            "ab.snetcap",
            "--station",
            "2",
            "--packed-index",
            "0x1234",
            "--value",
            "42.5",
            "--duplicate-ab",
        ])
        .expect("simulate parses");
        assert!(matches!(
            simulate.command,
            SnetCommand::Simulate {
                duplicate_ab: true,
                ..
            }
        ));

        let replay =
            Cli::try_parse_from(["snet", "replay", "ab.snetcap", "--persist"]).expect("replay");
        assert!(matches!(
            replay.command,
            SnetCommand::Replay { persist: true, .. }
        ));

        // Replay must default to validation only, never persistence.
        let dry = Cli::try_parse_from(["snet", "replay", "ab.snetcap"]).expect("dry replay");
        assert!(matches!(
            dry.command,
            SnetCommand::Replay { persist: false, .. }
        ));
    }

    #[test]
    fn simulate_requires_exactly_one_value_source() {
        assert!(Cli::try_parse_from([
            "snet",
            "simulate",
            "--to",
            "ab.snetcap",
            "--station",
            "2",
            "--packed-index",
            "0x1234",
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "snet",
            "simulate",
            "--to",
            "ab.snetcap",
            "--station",
            "2",
            "--packed-index",
            "0x1234",
            "--value",
            "1.0",
            "--raw-value",
            "0x3f800000",
        ])
        .is_err());
    }

    #[test]
    fn parses_check_for_live_and_offline_verification() {
        let live = Cli::try_parse_from([
            "snet",
            "check",
            "--interface-address",
            "192.0.2.20",
            "--multicast-group",
            "225.10.10.0",
            "--project",
            "CS01",
            "--project",
            "CS02",
            "--require-station",
            "1",
            "--require-station",
            "2",
            "--capture",
            "snet-a.snetcap",
            "--report",
            "snet-a.json",
        ])
        .expect("live power-on check parses");
        let SnetCommand::Check { check, .. } = live.command else {
            panic!("expected a check");
        };
        assert_eq!(check.required_stations, vec![1, 2]);
        assert_eq!(check.project_directories.len(), 2);
        assert_eq!(
            check.multicast_groups,
            vec!["225.10.10.0".parse::<std::net::Ipv4Addr>().unwrap()]
        );

        let offline = Cli::try_parse_from([
            "snet",
            "check",
            "--input",
            "snet-a.snetcap",
            "--output",
            "json",
        ])
        .expect("offline power-on check parses");
        assert!(matches!(offline.output, OutputFormat::Json));

        // The old subcommand name still resolves to the same command.
        let alias = Cli::try_parse_from(["snet", "power-on-check", "--input", "snet-a.snetcap"])
            .expect("power-on-check alias parses");
        assert!(matches!(alias.command, SnetCommand::Check { .. }));
    }

    #[test]
    fn remap_and_set_address_stay_offline_by_default() {
        let remap = Cli::try_parse_from([
            "snet",
            "project",
            "remap",
            r"C:\DCS\CS01",
            "--data-directory",
            "Data01",
            "--mapping",
            "map.csv",
        ])
        .expect("remap preview parses");
        assert!(matches!(
            remap.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::Remap { to: None, .. }
            })
        ));

        let range = Cli::try_parse_from([
            "snet",
            "project",
            "set-range",
            r"C:\DCS\CS01",
            "--data-directory",
            "Data01",
            "--range",
            "TAG0201:0:15",
            "--range",
            "AO0001:-100:100",
        ])
        .expect("set-range preview parses");
        match range.command {
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::SetRange { to, ranges, .. },
            }) => {
                assert!(to.is_none());
                assert_eq!(ranges.len(), 2);
                assert_eq!((ranges[1].low, ranges[1].high), (-100.0, 100.0));
            }
            _ => panic!("expected set-range"),
        }
        assert!(Cli::try_parse_from([
            "snet",
            "project",
            "set-range",
            r"C:\DCS\CS01",
            "--data-directory",
            "Data01",
        ])
        .is_err());

        let address = Cli::try_parse_from([
            "snet",
            "project",
            "set-snet-address",
            r"C:\DCS\CS01",
            "--data-directory",
            "Data01",
            "--address",
            "3",
        ])
        .expect("address preview parses");
        assert!(matches!(
            address.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::SetSnetAddress { to: None, .. }
            })
        ));
    }

    #[test]
    fn parses_the_library_level_editors_as_previews_unless_to_is_given() {
        let station = Cli::try_parse_from([
            "snet",
            "project",
            "station",
            r"C:\DCS\P",
            "--spec",
            "ops.json",
        ])
        .expect("station preview parses");
        assert!(matches!(
            station.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::Station { to: None, .. }
            })
        ));
        assert!(Cli::try_parse_from(["snet", "project", "station", r"C:\DCS\P"]).is_err());

        let new = Cli::try_parse_from([
            "snet",
            "project",
            "new",
            "--spec",
            "new.json",
            "--template",
            r"C:\DCS\P",
            "--to",
            r"C:\DCS\NEW",
        ])
        .expect("project new parses");
        match new.command {
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::New { template, to, .. },
            }) => {
                assert_eq!(template, Some(PathBuf::from(r"C:\DCS\P")));
                assert_eq!(to, Some(PathBuf::from(r"C:\DCS\NEW")));
            }
            _ => panic!("expected project new"),
        }

        let hardware = Cli::try_parse_from([
            "snet",
            "project",
            "hardware-edit",
            r"C:\DCS\P",
            "--data-directory",
            "Data01",
            "--spec",
            "hw.json",
        ])
        .expect("hardware-edit parses");
        assert!(matches!(
            hardware.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::HardwareEdit { to: None, .. }
            })
        ));
        assert!(Cli::try_parse_from([
            "snet",
            "project",
            "hardware-edit",
            r"C:\DCS\P",
            "--spec",
            "hw.json",
        ])
        .is_err());

        let points = Cli::try_parse_from([
            "snet",
            "project",
            "edit-points",
            r"C:\DCS\P",
            "--data-directory",
            "Data01",
            "--spec",
            "points.json",
            "--system-dir",
            r"C:\UWin\System",
        ])
        .expect("edit-points --system-dir parses");
        assert!(matches!(
            points.command,
            SnetCommand::Project(SnetProjectArgs {
                command: SnetProjectCommand::EditPoints {
                    system_dir: Some(_),
                    ..
                }
            })
        ));

        let history = Cli::try_parse_from([
            "snet",
            "history",
            "config-edit",
            r"C:\DCS\P",
            "--spec",
            "hist.json",
        ])
        .expect("config-edit parses");
        match history.command {
            SnetCommand::History(SnetHistoryArgs {
                command: SnetHistoryCommand::ConfigEdit { data, to, .. },
            }) => {
                assert_eq!(data, "Data63");
                assert!(to.is_none());
            }
            _ => panic!("expected history config-edit"),
        }

        let pic = Cli::try_parse_from([
            "snet",
            "pic",
            "edit",
            r"C:\DCS\P",
            "--spec",
            "pic.json",
            "--to",
            r"C:\DCS\OUT",
        ])
        .expect("pic edit parses");
        assert!(matches!(
            pic.command,
            SnetCommand::Pic(SnetPicArgs {
                command: SnetPicCommand::Edit { to: Some(_), .. }
            })
        ));
    }

    #[test]
    fn apu_structure_needs_exactly_one_target() {
        let station = Cli::try_parse_from([
            "snet",
            "apu",
            "structure",
            r"C:\DCS\P",
            "--data-directory",
            "Data01",
            "--spec",
            "s.json",
        ])
        .expect("station target parses");
        assert!(matches!(
            station.command,
            SnetCommand::Apu(SnetApuArgs {
                command: SnetApuCommand::Structure {
                    library: false,
                    to: None,
                    ..
                }
            })
        ));
        let library = Cli::try_parse_from([
            "snet",
            "apu",
            "structure",
            r"C:\DCS\P",
            "--library",
            "--spec",
            "s.json",
        ])
        .expect("library target parses");
        assert!(matches!(
            library.command,
            SnetCommand::Apu(SnetApuArgs {
                command: SnetApuCommand::Structure {
                    library: true,
                    data_directory: None,
                    ..
                }
            })
        ));
        // Neither, or both, is an error.
        assert!(
            Cli::try_parse_from(["snet", "apu", "structure", r"C:\DCS\P", "--spec", "s.json"])
                .is_err()
        );
        assert!(Cli::try_parse_from([
            "snet",
            "apu",
            "structure",
            r"C:\DCS\P",
            "--library",
            "--data-directory",
            "Data01",
            "--spec",
            "s.json"
        ])
        .is_err());
    }
}

#[derive(ClapArgs)]
pub struct CheckChannelArgs {
    /// 模件索引（报文里的 module_index），例如 9；`--all` 时不需要
    #[arg(long, required_unless_present = "all")]
    pub module: Option<u8>,
    /// 通道号，例如 5；`--all` 时不需要
    #[arg(long, required_unless_present = "all")]
    pub channel: Option<u8>,
    /// 期望链接到该通道的点（packed_index）；不给则只核对通道本身
    #[arg(long)]
    pub point: Option<u16>,
    /// 量程下限（默认 0）
    #[arg(long, default_value_t = 0.0)]
    pub range_low: f64,
    /// 量程上限（默认 100）
    #[arg(long, default_value_t = 100.0)]
    pub range_high: f64,
    /// 已有抓包文件；给了就不再实时接收
    #[arg(long, value_name = "PATH")]
    pub from_capture: Option<PathBuf>,
    /// 本机在 SNet 网段的地址，例如 192.0.2.240（实时接收必需）
    #[arg(long, value_name = "IP")]
    pub interface_address: Option<std::net::Ipv4Addr>,
    /// 组播接收绑定地址
    #[arg(long, default_value = "0.0.0.0:46286", value_name = "IP:PORT")]
    pub bind_address: std::net::SocketAddr,
    /// 实时接收时长（秒）
    #[arg(long, default_value_t = 8, value_name = "SECONDS")]
    pub duration_seconds: u64,
    /// 顺便保存本次抓包
    #[arg(long, value_name = "PATH")]
    pub capture: Option<PathBuf>,
    /// 判定容差（占量程百分比，默认 0.5）
    #[arg(long, default_value_t = 0.5)]
    pub tolerance_percent: f64,
    /// 反作用点：20 mA 对应量程下限（温控阀多为气关）
    #[arg(long)]
    pub invert: bool,
    /// 工程根目录：自动读取量程与作用方向（dev_v1.db 转化块）
    #[arg(long, value_name = "DIRECTORY")]
    pub project: Option<PathBuf>,
    /// 整柜扫描：逐条核对。给 --project 时按工程里已链接的点，
    /// 不给时按抓包里实际出现的通道；再给 --module 则只扫该模件
    #[arg(long)]
    pub all: bool,
}

#[derive(ClapArgs)]
pub struct IndexSource {
    pub project: PathBuf,
    /// Optional System folder for block and unit names.
    #[arg(long)]
    pub system_dir: Option<PathBuf>,
    /// Zero-based control station (Data01 = 0).
    #[arg(long, value_parser=clap::value_parser!(u8).range(0..=62))]
    pub station: Option<u8>,
}

#[derive(ClapArgs)]
pub struct AnalysisArgs {
    #[command(flatten)]
    pub source: IndexSource,
    /// Exact tag. Repeat for multiple points.
    #[arg(long = "point", required_unless_present = "module")]
    pub points: Vec<String>,
    /// Select linked channels on one module.
    #[arg(long)]
    pub module: Option<u8>,
    /// History folder, e.g. Data63.
    #[arg(long)]
    pub data: Option<String>,
    /// Local time or RFC 3339.
    #[arg(long,conflicts_with_all=["last","days"])]
    pub from: Option<String>,
    /// Inclusive end; defaults to the last history timestamp.
    #[arg(long)]
    pub to: Option<String>,
    /// Relative to --to or latest recorded history, e.g. 30m, 2h, 1d.
    #[arg(long, conflicts_with = "days")]
    pub last: Option<String>,
    /// Window length, 1..366 days. Compare defaults to two days.
    #[arg(long)]
    pub days: Option<u32>,
}

#[derive(ClapArgs)]
pub struct DiagnosticWindow {
    #[command(flatten)]
    pub source: IndexSource,
    /// History directory, e.g. Data63.
    #[arg(long)]
    pub data: Option<String>,
    /// Local time or RFC 3339.
    #[arg(long, conflicts_with = "last")]
    pub from: Option<String>,
    /// End time (default: latest history file timestamp).
    #[arg(long)]
    pub to: Option<String>,
    /// Duration ending at --to, e.g. 30m or 2h. Default 30m, at most 24h for devices.
    #[arg(long)]
    pub last: Option<String>,
}
#[derive(Subcommand)]
pub enum PidCommand {
    /// Analyze automatic error crossings, limits, manual mode and parameter changes.
    Analyze {
        #[command(flatten)]
        window: DiagnosticWindow,
        /// Point, device name or block symbol.
        #[arg(long)]
        tag: String,
    },
}
#[derive(Subcommand)]
pub enum MotorCommand {
    /// Align start, output, feedback and fault history with operations and optional I/O.
    Diagnose {
        #[command(flatten)]
        window: DiagnosticWindow,
        /// Point, device name or block symbol.
        #[arg(long)]
        tag: String,
        /// Existing capture; never opens a live socket.
        #[arg(long)]
        capture: Option<PathBuf>,
    },
}
#[derive(Subcommand)]
pub enum CaptureCommand {
    /// Group frames by sender, station and project, with version and status evidence.
    Summary { file: PathBuf },
}
