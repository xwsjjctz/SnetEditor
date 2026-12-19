//! Output helpers shared by every command.

use anyhow::Result;
use comfy_table::{modifiers::UTF8_ROUND_CORNERS, presets::UTF8_FULL_CONDENSED, Table};
use serde::Serialize;

/// Rendered by `print_json`, or formatted by each command's text renderer.
pub use crate::args::OutputFormat;

pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// One bordered table, printed to stdout.
pub fn print_text_table(headers: &[&str], rows: impl IntoIterator<Item = Vec<String>>) {
    println!("{}", render_table(headers, rows));
}

/// A label/value listing, printed to stdout.
pub fn print_text_details(rows: impl IntoIterator<Item = (&'static str, String)>) {
    println!(
        "{}",
        render_table(
            &[],
            rows.into_iter()
                .map(|(label, value)| vec![label.into(), value])
        )
    );
}

pub fn render_table(headers: &[&str], rows: impl IntoIterator<Item = Vec<String>>) -> String {
    let mut table = Table::new();
    table
        .load_preset(UTF8_FULL_CONDENSED)
        .apply_modifier(UTF8_ROUND_CORNERS);
    if !headers.is_empty() {
        table.set_header(headers);
    }
    for row in rows {
        table.add_row(row);
    }
    table.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_keep_every_column_and_row() {
        let rendered = render_table(
            &["station", "tag"],
            vec![vec!["2".to_string(), "TAG0303".to_string()]],
        );
        assert!(rendered.contains("station"));
        assert!(rendered.contains("TAG0303"));
    }

    #[test]
    fn detail_rows_render_label_and_value_without_a_header() {
        let rendered = render_table(&[], vec![vec!["bytes".to_string(), "42".to_string()]]);
        assert!(rendered.contains("bytes"));
        assert!(rendered.contains("42"));
    }
}
