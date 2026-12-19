//! 终端表格渲染：按显示宽度对齐（中日韩字符占两格），供 `snet check` 与
//! `snet check-channel` 共用。
//!
//! 只做最小必要功能：算宽度、补空格、画一个带边框的表格。没有颜色、没有换行
//! 处理——现场终端五花八门，越简单越不会出错。

/// 一个字符在等宽终端里占几格。CJK、全角标点算 2，其余算 1。
fn char_width(c: char) -> usize {
    let code = c as u32;
    match code {
        0x1100..=0x115F        // 谚文字母
        | 0x2E80..=0x303E      // CJK 部首、标点
        | 0x3041..=0x33FF      // 假名、CJK 兼容
        | 0x3400..=0x4DBF      // CJK 扩展 A
        | 0x4E00..=0x9FFF      // CJK 基本区
        | 0xA000..=0xA4CF      // 彝文
        | 0xAC00..=0xD7A3      // 谚文音节
        | 0xF900..=0xFAFF      // CJK 兼容表意
        | 0xFE30..=0xFE4F      // CJK 兼容形式
        | 0xFF00..=0xFF60      // 全角 ASCII
        | 0xFFE0..=0xFFE6      // 全角符号
        | 0x20000..=0x3FFFD    // CJK 扩展 B+
        => 2,
        0x0300..=0x036F => 0, // 组合附加符号
        _ => 1,
    }
}

/// 字符串在终端里的显示宽度。
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// 右侧补空格到指定显示宽度。
pub fn pad_right(text: &str, width: usize) -> String {
    let current = display_width(text);
    if current >= width {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len() + width - current);
    out.push_str(text);
    out.push_str(&" ".repeat(width - current));
    out
}

/// 数字右对齐：左侧补空格。
pub fn pad_left(text: &str, width: usize) -> String {
    let current = display_width(text);
    if current >= width {
        return text.to_owned();
    }
    let mut out = " ".repeat(width - current);
    out.push_str(text);
    out
}

/// 画一个带边框的表格。`align_right` 标记哪些列右对齐（一般是数值列）。
pub fn render(headers: &[&str], rows: &[Vec<String>], align_right: &[bool]) -> String {
    if headers.is_empty() {
        return String::new();
    }
    let columns = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| display_width(h)).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate().take(columns) {
            widths[index] = widths[index].max(display_width(cell));
        }
    }

    let mut out = String::new();
    let border = |left: &str, mid: &str, right: &str| {
        let mut line = String::from(left);
        for (index, width) in widths.iter().enumerate() {
            line.push_str(&"─".repeat(width + 2));
            line.push_str(if index + 1 == widths.len() {
                right
            } else {
                mid
            });
        }
        line
    };

    out.push_str(&border("┌", "┬", "┐"));
    out.push('\n');
    out.push('│');
    for (index, header) in headers.iter().enumerate() {
        out.push(' ');
        out.push_str(&pad_right(header, widths[index]));
        out.push(' ');
        out.push('│');
    }
    out.push('\n');
    out.push_str(&border("├", "┼", "┤"));
    out.push('\n');

    for row in rows {
        out.push('│');
        for (index, width) in widths.iter().enumerate().take(columns) {
            let cell = row.get(index).map(String::as_str).unwrap_or("");
            let padded = if align_right.get(index).copied().unwrap_or(false) {
                pad_left(cell, *width)
            } else {
                pad_right(cell, *width)
            };
            out.push(' ');
            out.push_str(&padded);
            out.push(' ');
            out.push('│');
        }
        out.push('\n');
    }
    out.push_str(&border("└", "┴", "┘"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_characters_count_as_two_cells() {
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("阀门"), 4);
        assert_eq!(display_width("TE0401 温度"), 11);
    }

    #[test]
    fn padding_aligns_mixed_scripts() {
        assert_eq!(pad_right("阀门", 6), "阀门  ");
        assert_eq!(pad_left("12", 4), "  12");
        assert_eq!(display_width(&pad_right("阀门", 6)), 6);
    }

    #[test]
    fn table_rows_have_equal_display_width() {
        let table = render(
            &["通道", "值"],
            &[
                vec!["m9/ch5".into(), "4.0068".into()],
                vec!["阀门".into(), "1".into()],
            ],
            &[false, true],
        );
        let widths: Vec<usize> = table.lines().map(display_width).collect();
        assert!(widths.windows(2).all(|pair| pair[0] == pair[1]), "{table}");
    }
}
