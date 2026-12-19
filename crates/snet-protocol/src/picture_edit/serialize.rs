//! Lossless `.pic` / `.glr` text writer.
//!
//! Byte identity is checked by round-tripping existing files. New edits
//! require separate comparison with an editor save. Write one value per line:
//!
//! * a **count line** (written as `"0  \n"` first and
//!   overwritten with the real count afterwards) opens every `<P>`, `<E>`, `<A>`, `<L>` and
//!   `<r_l> / <r_st> / <r_f> / <r_dt>` record, so a one-digit count is stored as `"7  "`
//!   (digit plus two spaces) and a two-digit one as `"10 "`;
//! * text values are written between double quotes **without escaping** and may contain real
//!   line breaks (they count as one value);
//! * floats go through C `%g` (6 significant digits), integers through `itoa`.
//!
//! The parsed [`Picture`] model trims every line, so this writer puts the padding back. The
//! `#[ignore]` round-trip test (`SNET_PICTURE_PROJECTS`) proves byte identity on real files.

use std::fmt::Write as _;

use encoding_rs::GB18030;

use crate::{
    error::{Error, Result},
    picture::{Picture, PictureObject, PictureProp},
};

/// Width of the count line (`"0  "` written by `PreWrite`).
pub const COUNT_WIDTH: usize = 3;

/// `<sfz>` header lines the vendor writes before the first object:
/// the picture's safety-zone mask (64-bit).
pub const DEFAULT_HEADER: [&str; 3] = ["<sfz>", "0", "</sfz>"];

/// A `.pic` / `.glr` as text: header lines, object tree and the exact line layout.
///
/// A `.pic` has one `<sfz>` header and one root; a gallery library (`.glr`) repeats the
/// `<sfz>` header in front of every root (gallery element). `Picture::roots[i]` is preceded by
/// `headers[i]`.
#[derive(Clone, Debug, PartialEq)]
pub struct PicDocument {
    /// Lines in front of each root, verbatim (normally `<sfz>`, the zone mask, `</sfz>`).
    pub headers: Vec<Vec<String>>,
    pub picture: Picture,
    /// Lines after the last `</O>` (normally none).
    pub trailer: Vec<String>,
    /// Gallery libraries (`.glr`) are written with CRLF line ends, pictures with LF.
    pub crlf: bool,
}

impl PicDocument {
    /// A one-root document with the default header (`<sfz> 0 </sfz>`).
    pub fn new(picture: Picture) -> Self {
        let headers = picture
            .roots
            .iter()
            .map(|_| DEFAULT_HEADER.iter().map(|s| (*s).to_owned()).collect())
            .collect();
        Self {
            headers,
            picture,
            trailer: Vec::new(),
            crlf: false,
        }
    }

    /// Parse decoded `.pic` / `.glr` text without losing any byte: the returned model writes
    /// back to the same text ([`PicDocument::to_text`]).
    ///
    /// Unlike `parse_picture` this keeps value lines untrimmed (count lines keep their
    /// padding, quoted multi-line texts keep inner spaces and stray `\r`). The typed readers in
    /// [`crate::picture_runtime`] tokenise whitespace-insensitively, so they work on both.
    pub fn parse(text: &str) -> Result<Self> {
        let crlf = text.split('\n').next().is_some_and(|l| l.ends_with('\r'));
        let mut lines: Vec<String> = text
            .split('\n')
            .map(|l| {
                if crlf {
                    l.strip_suffix('\r').unwrap_or(l).to_owned()
                } else {
                    l.to_owned()
                }
            })
            .collect();
        // `split` leaves one empty element after the final newline.
        if lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        let mut headers = Vec::new();
        let mut roots = Vec::new();
        let mut pending: Vec<String> = Vec::new();
        let mut index = 0;
        while index < lines.len() {
            if lines[index].trim() == "<O>" {
                index += 1;
                roots.push(parse_object_raw(&lines, &mut index)?);
                headers.push(std::mem::take(&mut pending));
            } else {
                pending.push(lines[index].clone());
                index += 1;
            }
        }
        if roots.is_empty() {
            return Err(Error::InvalidArgument(
                "no <O> object found: not a decoded UWin picture".into(),
            ));
        }
        Ok(Self {
            headers,
            picture: Picture { roots },
            trailer: pending,
            crlf,
        })
    }

    /// Serialise back to text (`\n` line ends, or CRLF for gallery libraries).
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (index, root) in self.picture.roots.iter().enumerate() {
            for line in self.headers.get(index).into_iter().flatten() {
                out.push_str(line);
                out.push('\n');
            }
            write_object(&mut out, root);
        }
        for line in &self.trailer {
            out.push_str(line);
            out.push('\n');
        }
        if self.crlf {
            out = out.replace('\n', "\r\n");
        }
        out
    }

    /// Serialise to the GBK bytes the vendor writes (before BlackBox encryption).
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        encode_text(&self.to_text())
    }
}

fn truncated() -> Error {
    Error::InvalidArgument("picture text is truncated inside an object".into())
}

fn number_of(line: &str) -> u32 {
    line.split_whitespace()
        .next()
        .and_then(|token| token.parse().ok())
        .unwrap_or(0)
}

fn parse_object_raw(lines: &[String], index: &mut usize) -> Result<PictureObject> {
    let mut object = PictureObject {
        kind: number_of(lines.get(*index).ok_or_else(truncated)?),
        ..PictureObject::default()
    };
    *index += 1;
    loop {
        let line = lines.get(*index).ok_or_else(truncated)?.trim();
        match line {
            "<Ps>" => {
                *index += 1;
                while lines.get(*index).ok_or_else(truncated)?.trim() != "</Ps>" {
                    if lines[*index].trim() == "<P>" {
                        *index += 1;
                        object.props.push(parse_prop_raw(lines, index)?);
                    } else {
                        *index += 1;
                    }
                }
                *index += 1;
            }
            "<Es>" => {
                *index += 1;
                let mut depth = 1;
                loop {
                    let inner = lines.get(*index).ok_or_else(truncated)?;
                    *index += 1;
                    let tag = inner.trim();
                    if tag == "<Es>" {
                        depth += 1;
                    } else if tag == "</Es>" {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    object.events.push(inner.clone());
                }
            }
            "<O>" => {
                *index += 1;
                object.children.push(parse_object_raw(lines, index)?);
            }
            "</O>" => {
                *index += 1;
                return Ok(object);
            }
            _ => *index += 1,
        }
    }
}

fn parse_prop_raw(lines: &[String], index: &mut usize) -> Result<PictureProp> {
    let mut raw: Vec<String> = Vec::new();
    let mut links = Vec::new();
    loop {
        let line = lines.get(*index).ok_or_else(truncated)?;
        *index += 1;
        match line.trim() {
            "</P>" => break,
            "<L>" => {
                let mut link = Vec::new();
                loop {
                    let inner = lines.get(*index).ok_or_else(truncated)?;
                    *index += 1;
                    if inner.trim() == "</L>" {
                        break;
                    }
                    link.push(inner.clone());
                }
                links.push(link);
            }
            _ => raw.push(line.clone()),
        }
    }
    if raw.len() < 2 {
        return Err(Error::InvalidArgument(
            "picture property without count/id".into(),
        ));
    }
    Ok(PictureProp {
        class: number_of(&raw[0]),
        id: number_of(&raw[1]),
        fields: raw.split_off(2),
        links,
    })
}

/// Text to GBK/GB18030 bytes; unmappable characters are an error (the vendor files are GBK).
pub fn encode_text(text: &str) -> Result<Vec<u8>> {
    let (bytes, _, errors) = GB18030.encode(text);
    if errors {
        return Err(Error::InvalidArgument(
            "text has characters outside GBK; the vendor files cannot hold them".into(),
        ));
    }
    Ok(bytes.into_owned())
}

/// Serialise a [`Picture`] with the default `<sfz>` header.
pub fn serialize_picture(picture: &Picture) -> String {
    PicDocument::new(picture.clone()).to_text()
}

/// `PreWrite`/`ReWrite` count line: digits left-aligned in three columns.
pub fn count_line(count: usize) -> String {
    format!("{count:<COUNT_WIDTH$}")
}

/// C `printf("%g", v)` for a `float` converted to `double` (as the vendor writer formats
/// floats): six significant digits, trailing zeros removed, exponent form below 1e-4 or from 1e6.
pub fn fmt_g(value: f64) -> String {
    let value = f64::from(value as f32);
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".into()
        } else {
            "0".into()
        };
    }
    if !value.is_finite() {
        return if value.is_nan() {
            "nan".into()
        } else if value > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    // Round to 6 significant digits through exponent notation to learn the decimal exponent.
    let sci = format!("{value:.5e}");
    let (mantissa, exp) = sci.split_once('e').expect("exponent form");
    let exp: i32 = exp.parse().expect("exponent");
    if !(-4..6).contains(&exp) {
        let mantissa = trim_zeros(mantissa);
        let sign = if exp < 0 { '-' } else { '+' };
        return format!("{mantissa}e{sign}{:02}", exp.abs());
    }
    let decimals = (5 - exp).max(0) as usize;
    trim_zeros(&format!("{value:.decimals$}"))
}

fn trim_zeros(text: &str) -> String {
    if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text.to_owned()
    }
}

/// Number of *values* in lines as the vendor counts them: a quoted text spanning several lines
/// is one value.
pub fn logical_value_count(lines: &[String]) -> usize {
    let mut count = 0;
    let mut open = false;
    for line in lines {
        if open {
            if line.ends_with('"') {
                open = false;
            }
            continue;
        }
        count += 1;
        if line.starts_with('"') && (line.len() == 1 || !line.ends_with('"')) {
            open = true;
        }
    }
    count
}

/// Recompute `prop.class` (the count line) from `prop.fields`: id + values before any `<Et>`.
pub fn recount_prop(prop: &mut PictureProp) {
    let end = prop
        .fields
        .iter()
        .position(|line| line == "<Et>")
        .unwrap_or(prop.fields.len());
    prop.class = (1 + logical_value_count(&prop.fields[..end])) as u32;
}

fn write_lines_padded(out: &mut String, lines: &[String], first_is_count: bool) {
    // The line right after an opening record tag is its count line.
    let mut after_open = first_is_count;
    for line in lines {
        if after_open {
            let _ = writeln!(out, "{:<COUNT_WIDTH$}", line);
            after_open = false;
            continue;
        }
        out.push_str(line);
        out.push('\n');
        after_open = matches!(
            line.as_str(),
            "<E>" | "<A>" | "<L>" | "<r_l>" | "<r_st>" | "<r_f>" | "<r_dt>"
        );
    }
}

fn write_prop(out: &mut String, prop: &PictureProp) {
    out.push_str("<P>\n");
    let _ = writeln!(out, "{}", count_line(prop.class as usize));
    let _ = writeln!(out, "{}", prop.id);
    // `<Et>` (enum table) follows the link in the vendor writer but the parser keeps it among
    // the plain fields: put the link back between value and table.
    let split = prop
        .fields
        .iter()
        .position(|line| line == "<Et>")
        .unwrap_or(prop.fields.len());
    for line in &prop.fields[..split] {
        out.push_str(line);
        out.push('\n');
    }
    for link in &prop.links {
        out.push_str("<L>\n");
        write_lines_padded(out, link, true);
        out.push_str("</L>\n");
    }
    for line in &prop.fields[split..] {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("</P>\n");
}

fn write_object(out: &mut String, object: &PictureObject) {
    out.push_str("<O>\n");
    let _ = writeln!(out, "{}", object.kind);
    out.push_str("<Ps>\n");
    for prop in &object.props {
        write_prop(out, prop);
    }
    out.push_str("</Ps>\n");
    out.push_str("<Es>\n");
    write_lines_padded(out, &object.events, false);
    out.push_str("</Es>\n");
    for child in &object.children {
        write_object(out, child);
    }
    out.push_str("</O>\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g_format_matches_c() {
        assert_eq!(fmt_g(0.0), "0");
        assert_eq!(fmt_g(566.5), "566.5");
        assert_eq!(fmt_g(-0.499992), "-0.499992");
        assert_eq!(fmt_g(100.0), "100");
        assert_eq!(fmt_g(1920.0), "1920");
        assert_eq!(fmt_g(123456.0), "123456");
        assert_eq!(fmt_g(1234567.0), "1.23457e+06");
        assert_eq!(fmt_g(0.0001), "0.0001");
        assert_eq!(fmt_g(0.00001), "1e-05");
        assert_eq!(fmt_g(12.345678), "12.3457");
        assert_eq!(fmt_g(f64::from(0.1_f32)), "0.1");
    }

    #[test]
    fn count_lines_are_padded() {
        assert_eq!(count_line(7), "7  ");
        assert_eq!(count_line(10), "10 ");
        assert_eq!(count_line(136), "136");
    }

    #[test]
    fn multi_line_text_counts_once() {
        let lines: Vec<String> = ["3", "0", "\"IF A THEN", "A.DS", "END IF\"", "\"\"", "9"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(logical_value_count(&lines), 5);
    }

    #[test]
    fn tiny_document_round_trips() {
        let text = "<sfz>\n0\n</sfz>\n<O>\n1001\n<Ps>\n<P>\n7  \n3\n1\n0\n0\n26\n3\n238\n</P>\n</Ps>\n<Es>\n<E>\n3  \n1\n0\n0\n<As>\n</As>\n</E>\n</Es>\n</O>\n";
        let doc = PicDocument::parse(text).unwrap();
        assert_eq!(doc.to_text(), text);
    }
}
