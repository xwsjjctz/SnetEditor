//! The small plain-text INI files next to the pictures: `keyboard.cfg` (`[Disable]`: which
//! runtime hot keys are blocked), `AutoRunPrg.cfg` (`[AutoRunPrg] HisSrv=`), `MakerSetting.cfg`
//! (`[ViewMenu]` editor view options) and the empty `PicScript.cfg`.
//!
//! They are CRLF text, no encryption. [`IniFile`] keeps every line, so an untouched file is
//! written back byte for byte; [`IniFile::set`] changes a value in place.

use crate::error::Result;
use crate::picture_edit::serialize::encode_text;
use encoding_rs::GB18030;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Line {
    Section(String),
    Entry { key: String, value: String },
    Other(String),
}

/// A line-preserving INI file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IniFile {
    lines: Vec<Line>,
    /// The file ended with a line break (the vendor writer always does).
    final_newline: bool,
}

impl IniFile {
    pub fn parse(bytes: &[u8]) -> Self {
        let (text, _, _) = GB18030.decode(bytes);
        let final_newline = text.ends_with("\r\n");
        let body = text.strip_suffix("\r\n").unwrap_or(&text);
        let lines = if text.is_empty() {
            Vec::new()
        } else {
            body.split("\r\n")
                .map(|line| {
                    if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                        Line::Section(name.to_owned())
                    } else if let Some((key, value)) = line.split_once('=') {
                        Line::Entry {
                            key: key.to_owned(),
                            value: value.to_owned(),
                        }
                    } else {
                        Line::Other(line.to_owned())
                    }
                })
                .collect()
        };
        Self {
            lines,
            final_newline,
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = self
            .lines
            .iter()
            .map(|line| match line {
                Line::Section(name) => format!("[{name}]"),
                Line::Entry { key, value } => format!("{key}={value}"),
                Line::Other(text) => text.clone(),
            })
            .collect::<Vec<_>>()
            .join("\r\n");
        if self.final_newline {
            out.push_str("\r\n");
        }
        out
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        encode_text(&self.to_text())
    }

    /// Value of `key` in `section`.
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let mut current = "";
        for line in &self.lines {
            match line {
                Line::Section(name) => current = name,
                Line::Entry { key: k, value } if current == section && k == key => {
                    return Some(value)
                }
                _ => {}
            }
        }
        None
    }

    /// Set a value: in place when the key exists, else appended to the end of the section
    /// (the section is created at the end of the file when missing; the position the vendor
    /// puts a *new* key at is unverified).
    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        let mut current = String::new();
        let mut last_in_section = None;
        for (at, line) in self.lines.iter_mut().enumerate() {
            match line {
                Line::Section(name) => {
                    current = name.clone();
                    if current == section {
                        last_in_section = Some(at);
                    }
                }
                Line::Entry { key: k, value: v } if current == section => {
                    last_in_section = Some(at);
                    if k == key {
                        *v = value.to_owned();
                        return;
                    }
                }
                _ => {}
            }
        }
        let entry = Line::Entry {
            key: key.to_owned(),
            value: value.to_owned(),
        };
        match last_in_section {
            Some(at) => self.lines.insert(at + 1, entry),
            None => {
                self.lines.push(Line::Section(section.to_owned()));
                self.lines.push(entry);
            }
        }
        self.final_newline = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_sets() {
        let text = "[Disable]\r\nalt_f4=0\r\nwin=0\r\n";
        let mut ini = IniFile::parse(text.as_bytes());
        assert_eq!(ini.to_bytes().unwrap(), text.as_bytes());
        assert_eq!(ini.get("Disable", "win"), Some("0"));
        ini.set("Disable", "win", "1");
        ini.set("Disable", "f1", "1");
        assert_eq!(ini.to_text(), "[Disable]\r\nalt_f4=0\r\nwin=1\r\nf1=1\r\n");
        assert_eq!(IniFile::parse(b"").to_bytes().unwrap(), b"");
    }
}
