//! Output formatting helpers for the `truenas` CLI.

use std::io::{self, Write};

use comfy_table::{ContentArrangement, Table, presets};

pub(crate) fn write_table<const N: usize>(
    out: &mut dyn Write,
    headers: [&str; N],
    rows: Vec<[String; N]>,
) -> io::Result<()> {
    let mut table = Table::new();
    table
        .load_style(presets::NOTHING)
        .set_content_arrangement(ContentArrangement::Disabled)
        .set_header(headers);
    for row in rows {
        table.add_row(row.map(|value| safe_cell(&value)));
    }
    for column in table.column_iter_mut() {
        column.set_padding((0, 2));
    }
    for line in table.trim_fmt().lines() {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

pub(crate) fn write_csv<const N: usize>(
    out: &mut dyn Write,
    headers: [&str; N],
    rows: Vec<[String; N]>,
) -> io::Result<()> {
    write_csv_row(out, headers.iter().copied())?;
    for row in rows {
        write_csv_row(out, row.iter().map(String::as_str))?;
    }
    Ok(())
}

fn write_csv_row<'a>(
    out: &mut dyn Write,
    fields: impl IntoIterator<Item = &'a str>,
) -> io::Result<()> {
    for (index, field) in fields.into_iter().enumerate() {
        if index > 0 {
            out.write_all(b",")?;
        }
        if field.contains([',', '"', '\n', '\r']) {
            out.write_all(b"\"")?;
            for ch in field.chars() {
                if ch == '"' {
                    out.write_all(b"\"\"")?;
                } else {
                    write!(out, "{ch}")?;
                }
            }
            out.write_all(b"\"")?;
        } else {
            out.write_all(field.as_bytes())?;
        }
    }
    writeln!(out)
}

pub(crate) fn safe_cell(value: &str) -> String {
    let mut cell = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !cell.ends_with(' ') {
                cell.push(' ');
            }
        } else if !ch.is_control() {
            cell.push(ch);
        }
    }
    if cell.is_empty() { "-".into() } else { cell }
}

#[test]
fn safe_cell_collapses_whitespace_and_drops_controls() {
    assert_eq!(safe_cell("tank\nwest"), "tank west");
    assert_eq!(safe_cell("tank\twest"), "tank west");
    assert_eq!(safe_cell("tank\n\twest"), "tank west");
    assert_eq!(safe_cell("\n\ttank"), " tank");
    assert_eq!(safe_cell("tank\t\n"), "tank ");
    assert_eq!(safe_cell("tank\u{1}west"), "tankwest");
}

pub(crate) fn utc_minute(timestamp: truenas_core::Timestamp) -> crate::Result<String> {
    let utc = timestamp.rfc3339()?;
    let (minute, _) = utc
        .rsplit_once(':')
        .ok_or(truenas_core::Error::UnexpectedResponse)?;
    Ok(format!("{minute}Z"))
}

pub(crate) fn binary_size(bytes: u64) -> String {
    let mut size = u128::from(bytes).saturating_mul(100);
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if size < 102_400 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{}.{:02} {unit}", size / 100, size % 100)
            };
        }
        size /= 1024;
    }
    format!("{bytes} B")
}
