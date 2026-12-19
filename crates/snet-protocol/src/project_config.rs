//! `ProjectCfg.cfg`: project header and station table (read-only).
//!
//! Layout (UWin 1.07a, project file format 4), on the
//! decrypted file (`43 02` container). See `docs/uwin-project-config.md`.
//!
//! ```text
//! 0x0000  u32 format (4)                 0x0010.. main record (0x25F0 bytes), offsets below
//! +0x000  u32 save counter
//! +0x004  u64 project ID (compare low 32 bits with creation time at +0x06C)
//! +0x00C  char[32] name    +0x02C char[64] comment
//! +0x06C  u32 created (Unix s)   +0x070 u32 modified (Unix s)
//! +0x074  u32 station count      +0x078 char[256] project path when last saved
//! +0x179  u8 project type        +0x17A char[6] "P1.0"   +0x182 i16 GPS clock-server address
//! +0x184  63 × 0x94 station records:
//!         +0x00 i32 station id (-1 = unused)  +0x04 i32 type (100.. control, 199 operator)
//!         +0x08 char[32] name  +0x28 u8 SNet address  +0x2C u32 controllers
//!         +0x30 char[66] comment  +0x72 u8 SNet work mode
//! 0x2600  u32 length of the user file (account data), stored masked at 0x2E00..
//! ```

use anyhow::{bail, ensure, Result};
use serde::Serialize;

const MAIN: usize = 0x10;
const MAIN_LEN: usize = 0x25F0;
const STATIONS: usize = 0x184;
const STATION_LEN: usize = 0x94;
const STATION_SLOTS: usize = 63;
const USER_FILE_LEN: usize = 0x2600;
/// Station type of an operator station.
pub const OPERATOR_STATION: i32 = 199;

#[derive(Clone, Debug, Serialize)]
pub struct ProjectConfig {
    pub format: u32,
    /// Save counter stored in the project header.
    pub save_counter: u32,
    pub project_id: u64,
    pub project_id_hex: String,
    pub name: String,
    pub comment: String,
    pub created: i64,
    pub modified: i64,
    pub saved_path: String,
    pub project_type: u8,
    /// `+0x178`, 0 / 1 in the samples; meaning unknown.
    pub flag_178: u8,
    pub format_tag: String,
    /// `+0x180` (1 in both samples); meaning unknown.
    pub word_180: u16,
    /// SNet address of the global GPS clock server; `None` when -1 (off).
    pub gps_clock_server: Option<i16>,
    pub stations: Vec<StationConfig>,
    /// Length of the masked user account file (never decoded by snet).
    pub user_file_bytes: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StationConfig {
    /// 0..62; `DataNN` folder = id + 1, and the station index in SNet frames.
    pub id: i32,
    pub data_directory: String,
    /// `System/Info0.ini [CtlStnType]` code (100 UW500a …) or 199 operator station.
    pub station_type: i32,
    pub name: String,
    pub snet_address: u8,
    pub controllers: u32,
    pub comment: String,
    /// `Language/0/0.ini [PrjInfo_Pulic_SNetWorkMode]` index (1 = 运行操作).
    pub snet_mode: u8,
}

impl StationConfig {
    pub fn is_operator(&self) -> bool {
        self.station_type == OPERATOR_STATION
    }
}

fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    encoding_rs::GBK.decode(&bytes[..end]).0.into_owned()
}

impl ProjectConfig {
    /// `bytes` is the decrypted file.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() >= MAIN + MAIN_LEN,
            "ProjectCfg.cfg is {} bytes, shorter than its 0x2600-byte main record",
            bytes.len()
        );
        let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let format = u32_at(0);
        if format != 4 {
            bail!("ProjectCfg.cfg format {format}; only format 4 (UWin 1.07a) is supported");
        }
        let m = |o: usize| MAIN + o;
        let project_id = u64::from_le_bytes(bytes[m(4)..m(12)].try_into().unwrap());
        let gps = i16::from_le_bytes([bytes[m(0x182)], bytes[m(0x183)]]);
        let mut stations = Vec::new();
        for slot in 0..STATION_SLOTS {
            let r = m(STATIONS + slot * STATION_LEN);
            let record = &bytes[r..r + STATION_LEN];
            let id = i32::from_le_bytes(record[0..4].try_into().unwrap());
            if !(0..STATION_SLOTS as i32).contains(&id) {
                continue;
            }
            stations.push(StationConfig {
                id,
                data_directory: format!("Data{:02}", id + 1),
                station_type: i32::from_le_bytes(record[4..8].try_into().unwrap()),
                name: text(&record[0x08..0x28]),
                snet_address: record[0x28],
                controllers: u32::from_le_bytes(record[0x2C..0x30].try_into().unwrap()),
                comment: text(&record[0x30..0x72]),
                snet_mode: record[0x72],
            });
        }
        Ok(Self {
            format,
            save_counter: u32_at(m(0)),
            project_id,
            project_id_hex: format!("0x{project_id:016X}"),
            name: text(&bytes[m(0x0C)..m(0x2C)]),
            comment: text(&bytes[m(0x2C)..m(0x6C)]),
            created: i64::from(u32_at(m(0x6C))),
            modified: i64::from(u32_at(m(0x70))),
            saved_path: text(&bytes[m(0x78)..m(0x178)]),
            project_type: bytes[m(0x179)],
            flag_178: bytes[m(0x178)],
            format_tag: text(&bytes[m(0x17A)..m(0x180)]),
            word_180: u16::from_le_bytes([bytes[m(0x180)], bytes[m(0x181)]]),
            gps_clock_server: (gps != -1).then_some(gps),
            stations,
            user_file_bytes: (bytes.len() >= USER_FILE_LEN + 4).then(|| u32_at(USER_FILE_LEN)),
        })
    }
}

/// `[CtlStnType]` of `System/Info0.ini`: `UW500a=100,2,2` → (100, "UW500a").
pub fn station_type_names(info_ini: &[u8]) -> Vec<(i32, String)> {
    let text = encoding_rs::GBK.decode(info_ini).0;
    let mut in_section = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[CtlStnType]";
        } else if in_section {
            if let Some((name, value)) = line.split_once('=') {
                if let Some(Ok(code)) = value.split(',').next().map(|c| c.trim().parse()) {
                    out.push((code, name.trim().to_owned()));
                }
            }
        }
    }
    out
}

/// `SnetWorkMode<n>=` of `Language/0/0.ini [PrjInfo_Pulic_SNetWorkMode]`.
pub fn snet_mode_names(language_ini: &[u8]) -> Vec<(u8, String)> {
    let text = encoding_rs::GBK.decode(language_ini).0;
    let mut in_section = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[PrjInfo_Pulic_SNetWorkMode]";
        } else if in_section {
            if let Some((key, value)) = line.split_once('=') {
                if let Some(Ok(n)) = key.strip_prefix("SnetWorkMode").map(str::parse) {
                    out.push((n, value.trim().to_owned()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut b = vec![0u8; 0x38F8];
        b[0] = 4;
        let m = |o: usize| MAIN + o;
        b[m(0)] = 11;
        b[m(4)..m(12)].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_le_bytes());
        b[m(0x0C)..m(0x0C) + 8].copy_from_slice(b"CS01\0\0\0\0");
        b[m(0x6C)..m(0x70)].copy_from_slice(&0x64AE_42FBu32.to_le_bytes());
        b[m(0x182)..m(0x184)].copy_from_slice(&(-1i16).to_le_bytes());
        for slot in 0..STATION_SLOTS {
            let r = m(STATIONS + slot * STATION_LEN);
            b[r..r + 4].copy_from_slice(&(-1i32).to_le_bytes());
        }
        let cs = m(STATIONS);
        b[cs..cs + 4].copy_from_slice(&0i32.to_le_bytes());
        b[cs + 4..cs + 8].copy_from_slice(&100i32.to_le_bytes());
        b[cs + 8..cs + 11].copy_from_slice(b"CS1");
        b[cs + 0x28] = 4;
        b[cs + 0x2C] = 2;
        b[cs + 0x72] = 1;
        let os = m(STATIONS + 62 * STATION_LEN);
        b[os..os + 4].copy_from_slice(&62i32.to_le_bytes());
        b[os + 4..os + 8].copy_from_slice(&199i32.to_le_bytes());
        b[os + 8..os + 10].copy_from_slice(b"OS");
        b[USER_FILE_LEN..USER_FILE_LEN + 4].copy_from_slice(&2808u32.to_le_bytes());
        b
    }

    #[test]
    fn parses_header_and_stations() {
        let config = ProjectConfig::parse(&sample()).unwrap();
        assert_eq!(
            (config.save_counter, config.name.as_str()),
            (11, "CS01")
        );
        assert_eq!(config.project_id_hex, "0x0123456789ABCDEF");
        assert_eq!(config.created, 0x64AE_42FB);
        assert_eq!(config.gps_clock_server, None);
        assert_eq!(config.stations.len(), 2);
        let cs = &config.stations[0];
        assert_eq!(
            (cs.data_directory.as_str(), cs.name.as_str()),
            ("Data01", "CS1")
        );
        assert_eq!(
            (cs.station_type, cs.snet_address, cs.controllers),
            (100, 4, 2)
        );
        assert_eq!(cs.snet_mode, 1);
        assert!(config.stations[1].is_operator());
        assert_eq!(config.stations[1].data_directory, "Data63");
        assert_eq!(config.user_file_bytes, Some(2808));

        let mut old = sample();
        old[0] = 3;
        assert!(ProjectConfig::parse(&old).is_err());
    }

    #[test]
    fn reads_name_tables() {
        let info = encoding_rs::GBK
            .encode("[CtlStnType]\r\nUW500a=100,2,2\r\nUW500n=105,2,2\r\n\r\n[UWIN_URL]\r\nX=1\r\n")
            .0;
        assert_eq!(
            station_type_names(&info),
            vec![(100, "UW500a".into()), (105, "UW500n".into())]
        );
        let lang = encoding_rs::GBK
            .encode("[PrjInfo_Pulic_SNetWorkMode]\r\nSnetWorkMode0=初始化期\r\nSnetWorkMode1=运行操作\r\n[Other]\r\n")
            .0;
        assert_eq!(snet_mode_names(&lang)[1], (1, "运行操作".into()));
    }
}
